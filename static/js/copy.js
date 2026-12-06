// Copy buttons: a button with data-copy-target="some-id" copies the text of
// the element with that id. Buttons start hidden and are only shown when
// this script runs, so pages without JavaScript never show a dead button
// (the SQL can still be selected and copied by hand).
(function () {
  "use strict";

  function fallbackCopy(text) {
    var area = document.createElement("textarea");
    area.value = text;
    area.setAttribute("readonly", "");
    area.style.position = "fixed";
    area.style.opacity = "0";
    document.body.appendChild(area);
    area.select();
    var ok = false;
    try {
      ok = document.execCommand("copy");
    } catch (e) {
      ok = false;
    }
    document.body.removeChild(area);
    return ok ? Promise.resolve() : Promise.reject(new Error("copy failed"));
  }

  function copyText(text) {
    if (navigator.clipboard && window.isSecureContext) {
      return navigator.clipboard.writeText(text).catch(function () {
        return fallbackCopy(text);
      });
    }
    return fallbackCopy(text);
  }

  function selectContents(element) {
    var range = document.createRange();
    range.selectNodeContents(element);
    var selection = window.getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
  }

  document.querySelectorAll("[data-copy-target]").forEach(function (button) {
    var target = document.getElementById(button.getAttribute("data-copy-target"));
    if (!target) {
      return;
    }
    var status = button.parentElement.querySelector(".copy-status");
    var timer = null;

    function report(message) {
      if (!status) {
        return;
      }
      status.textContent = message;
      clearTimeout(timer);
      timer = setTimeout(function () {
        status.textContent = "";
      }, 3000);
    }

    button.hidden = false;
    button.addEventListener("click", function () {
      copyText(target.textContent).then(
        function () {
          report("Copied to clipboard.");
        },
        function () {
          // Leave the SQL selected so the user can copy it with the keyboard.
          selectContents(target);
          report("Could not copy automatically. The SQL is selected; press Ctrl+C (or Cmd+C).");
        }
      );
    });
  });
})();
