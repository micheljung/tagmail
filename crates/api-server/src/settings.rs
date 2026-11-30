//! `/api/settings/folders`: the owner's "show hidden folders" choice, kept
//! on the server so every device agrees.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response as HttpResponse;
use tagmail_api_core::Response;
use tagmail_api_core::dto::{FolderSettingsDto, FolderSettingsPatchDto};
use tagmail_store::settings;

use crate::auth::{internal, parse};
use crate::http::{AppState, to_http};

/// `GET /api/settings/folders`.
pub async fn folders(State(state): State<AppState>) -> HttpResponse {
    match state.auth.db().read(settings::show_hidden_folders).await {
        Ok(show_hidden) => to_http(Response::json(200, &FolderSettingsDto { show_hidden })),
        Err(e) => internal(e),
    }
}

/// `PATCH /api/settings/folders`.
pub async fn update_folders(State(state): State<AppState>, body: Bytes) -> HttpResponse {
    let dto: FolderSettingsPatchDto = match parse(&body) {
        Ok(dto) => dto,
        Err(resp) => return *resp,
    };
    let show = dto.show_hidden;
    let written = state
        .auth
        .db()
        .write(move |tx| settings::set_show_hidden_folders(tx, show).map(|_| show))
        .await;
    match written {
        Ok(show_hidden) => to_http(Response::json(200, &FolderSettingsDto { show_hidden })),
        Err(e) => internal(e),
    }
}
