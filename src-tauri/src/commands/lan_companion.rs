//! 局域网移动伴侣 Tauri 命令。

use tauri::State;

use crate::lan_companion::{LanCompanionManager, LanCompanionStateView};

#[tauri::command]
pub async fn lan_companion_get_state(
    state: State<'_, LanCompanionManager>,
) -> Result<LanCompanionStateView, String> {
    Ok(state.get_state_view().await)
}

#[tauri::command(rename_all = "camelCase")]
pub async fn lan_companion_update_config(
    state: State<'_, LanCompanionManager>,
    enabled: bool,
    port: Option<u16>,
    device_name: Option<String>,
) -> Result<LanCompanionStateView, String> {
    state.update_config(enabled, port, device_name).await
}

#[tauri::command]
pub async fn lan_companion_start_pairing(
    state: State<'_, LanCompanionManager>,
) -> Result<LanCompanionStateView, String> {
    state.start_pairing().await
}

#[tauri::command]
pub async fn lan_companion_cancel_pairing(
    state: State<'_, LanCompanionManager>,
) -> Result<LanCompanionStateView, String> {
    Ok(state.cancel_pairing().await)
}

#[tauri::command(rename_all = "camelCase")]
pub async fn lan_companion_revoke_device(
    state: State<'_, LanCompanionManager>,
    client_id: String,
) -> Result<LanCompanionStateView, String> {
    state.revoke_device(&client_id).await
}
