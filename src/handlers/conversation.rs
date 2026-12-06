//! Starting a new conversation.

use axum::extract::State;
use axum::response::Redirect;

use crate::AppState;

/// Clears the conversation history of the connected database, so the next
/// question is interpreted on its own.
pub async fn new_conversation(State(state): State<AppState>) -> Redirect {
    if state.connections.new_conversation().await {
        tracing::info!("started a new conversation");
        Redirect::to("/?msg=new_conversation")
    } else {
        Redirect::to("/?msg=not_connected")
    }
}
