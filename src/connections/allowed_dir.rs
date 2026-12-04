//! Restricting which database files users may open.
//!
//! Users type a file name relative to the databases directory. Two checks
//! keep them inside it:
//!
//! 1. A *lexical* check before touching the filesystem: absolute paths,
//!    drive prefixes and `..` are rejected outright, so the app can't be
//!    used to probe whether files exist elsewhere.
//! 2. A *canonical* check after resolving symlinks: the real path must
//!    still start with the real databases directory. This catches a
//!    symlink inside the folder that points outside it.

use std::io;
use std::path::{Component, Path, PathBuf};

use super::ConnectionError;

/// File extensions offered in the "available databases" list.
const DATABASE_EXTENSIONS: [&str; 3] = ["db", "sqlite", "sqlite3"];

/// The canonical (fully resolved) directory users may connect files from.
#[derive(Debug, Clone)]
pub struct AllowedDir {
    root: PathBuf,
}

/// A database file that passed the authorization checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedFile {
    /// Canonical absolute path. Used to open the file; never shown to users.
    pub path: PathBuf,
    /// Path relative to the databases directory, with `/` separators.
    /// This is the only form shown in the UI.
    pub name: String,
}

impl AllowedDir {
    /// Creates `dir` if needed and resolves it to its canonical form.
    pub async fn new(dir: &Path) -> io::Result<Self> {
        tokio::fs::create_dir_all(dir).await?;
        let root = tokio::fs::canonicalize(dir).await?;
        Ok(Self { root })
    }

    /// Resolves user input to a file inside the allowed directory.
    pub async fn resolve(&self, input: &str) -> Result<AllowedFile, ConnectionError> {
        let input = input.trim();
        if input.is_empty() {
            return Err(ConnectionError::EmptyPath);
        }

        let relative = Path::new(input);
        // `components()` splits a path into parts. Anything other than plain
        // names (and harmless `.`) could escape the directory.
        let only_plain_names = relative
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
        if !only_plain_names {
            return Err(ConnectionError::OutsideAllowedDir);
        }

        let path = tokio::fs::canonicalize(self.root.join(relative))
            .await
            .map_err(|err| ConnectionError::from_io(input, err))?;
        if !path.starts_with(&self.root) {
            return Err(ConnectionError::OutsideAllowedDir);
        }

        let name = self.display_name(&path);
        let metadata = tokio::fs::metadata(&path)
            .await
            .map_err(|err| ConnectionError::from_io(&name, err))?;
        if !metadata.is_file() {
            return Err(ConnectionError::NotAFile(name));
        }

        Ok(AllowedFile { path, name })
    }

    /// Database files directly inside the allowed directory, sorted by name.
    pub async fn list_databases(&self) -> io::Result<Vec<String>> {
        let mut entries = tokio::fs::read_dir(&self.root).await?;
        let mut names = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            let has_db_extension =
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        DATABASE_EXTENSIONS
                            .iter()
                            .any(|known| ext.eq_ignore_ascii_case(known))
                    });
            if has_db_extension && entry.file_type().await?.is_file() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        names.sort_unstable_by_key(|name| name.to_lowercase());
        Ok(names)
    }

    /// The path relative to the allowed directory, using `/` separators.
    fn display_name(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh allowed dir inside a unique temp directory. The temp dir's
    /// parent is returned too, so tests can place files *outside* it.
    async fn setup(name: &str) -> (AllowedDir, PathBuf) {
        let base =
            std::env::temp_dir().join(format!("querymind-allowed-{}-{name}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&base).await;
        let allowed = AllowedDir::new(&base.join("databases")).await.unwrap();
        (allowed, base)
    }

    async fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await.unwrap();
        }
        tokio::fs::write(path, b"x").await.unwrap();
    }

    #[tokio::test]
    async fn creates_missing_directory() {
        let (allowed, base) = setup("create").await;
        assert!(allowed.root.is_dir());
        let _ = tokio::fs::remove_dir_all(base).await;
    }

    #[tokio::test]
    async fn resolves_files_inside_the_directory() {
        let (allowed, base) = setup("inside").await;
        touch(&base.join("databases/shop.db")).await;
        touch(&base.join("databases/archive/2025.sqlite")).await;

        let file = allowed.resolve("  shop.db ").await.unwrap();
        assert_eq!(file.name, "shop.db");
        assert!(file.path.is_absolute());

        let nested = allowed.resolve("archive/2025.sqlite").await.unwrap();
        assert_eq!(nested.name, "archive/2025.sqlite");

        let dotted = allowed.resolve("./shop.db").await.unwrap();
        assert_eq!(dotted.name, "shop.db");

        let _ = tokio::fs::remove_dir_all(base).await;
    }

    #[tokio::test]
    async fn rejects_escapes_without_touching_the_filesystem() {
        let (allowed, base) = setup("escape").await;
        // A real file just outside the allowed directory.
        let outside = base.join("secret.db");
        touch(&outside).await;

        let inputs = [
            "../secret.db".to_owned(),
            "archive/../../secret.db".to_owned(),
            outside.to_string_lossy().into_owned(),
            "/etc/passwd".to_owned(),
        ];
        for input in &inputs {
            let err = allowed.resolve(input).await.unwrap_err();
            assert!(
                matches!(err, ConnectionError::OutsideAllowedDir),
                "{input:?} gave {err:?}"
            );
        }

        let _ = tokio::fs::remove_dir_all(base).await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn rejects_windows_drive_and_unc_paths() {
        let (allowed, base) = setup("windows").await;
        for input in [
            r"C:\Windows\win.ini",
            r"C:secret.db",
            r"\\server\share\x.db",
        ] {
            let err = allowed.resolve(input).await.unwrap_err();
            assert!(
                matches!(err, ConnectionError::OutsideAllowedDir),
                "{input:?}"
            );
        }
        let _ = tokio::fs::remove_dir_all(base).await;
    }

    #[tokio::test]
    async fn rejects_symlink_pointing_outside() {
        let (allowed, base) = setup("symlink").await;
        let outside = base.join("secret.db");
        touch(&outside).await;
        let link = base.join("databases/link.db");

        #[cfg(unix)]
        let created = tokio::fs::symlink(&outside, &link).await;
        #[cfg(windows)]
        let created = tokio::fs::symlink_file(&outside, &link).await;

        // Creating symlinks needs extra privileges on Windows; skip if denied.
        if created.is_err() {
            eprintln!("skipping: could not create symlink");
            let _ = tokio::fs::remove_dir_all(base).await;
            return;
        }
        let err = allowed.resolve("link.db").await.unwrap_err();
        assert!(matches!(err, ConnectionError::OutsideAllowedDir), "{err:?}");

        let _ = tokio::fs::remove_dir_all(base).await;
    }

    #[tokio::test]
    async fn reports_missing_files_and_directories() {
        let (allowed, base) = setup("missing").await;
        tokio::fs::create_dir_all(base.join("databases/folder.db"))
            .await
            .unwrap();

        assert!(matches!(
            allowed.resolve("nope.db").await.unwrap_err(),
            ConnectionError::NotFound(name) if name == "nope.db"
        ));
        assert!(matches!(
            allowed.resolve("folder.db").await.unwrap_err(),
            ConnectionError::NotAFile(name) if name == "folder.db"
        ));
        assert!(matches!(
            allowed.resolve("   ").await.unwrap_err(),
            ConnectionError::EmptyPath
        ));

        let _ = tokio::fs::remove_dir_all(base).await;
    }

    #[tokio::test]
    async fn error_messages_never_contain_absolute_paths() {
        let (allowed, base) = setup("messages").await;
        let root = allowed.root.to_string_lossy().into_owned();
        for input in ["nope.db", "../x.db", ""] {
            let message = allowed.resolve(input).await.unwrap_err().to_string();
            assert!(!message.contains(&root), "{message}");
        }
        let _ = tokio::fs::remove_dir_all(base).await;
    }

    #[tokio::test]
    async fn lists_database_files_only() {
        let (allowed, base) = setup("list").await;
        for name in ["b.sqlite", "A.db", "c.SQLITE3", "notes.txt", "db"] {
            touch(&base.join("databases").join(name)).await;
        }
        tokio::fs::create_dir_all(base.join("databases/dir.db"))
            .await
            .unwrap();

        let names = allowed.list_databases().await.unwrap();
        assert_eq!(names, ["A.db", "b.sqlite", "c.SQLITE3"]);

        let _ = tokio::fs::remove_dir_all(base).await;
    }
}
