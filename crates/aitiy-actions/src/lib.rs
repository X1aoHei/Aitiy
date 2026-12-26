use aitiy_config::ActionId;
use aitiy_platform::{ActionExecutor, PlatformError};
use tracing::info;

/// Dispatches high-level `ActionId` commands through the platform-specific executor.
pub fn execute_action(
    action: &ActionId,
    executor: &dyn ActionExecutor,
) -> Result<(), PlatformError> {
    info!(?action, "Executing Aitiy action");
    match action {
        ActionId::BrowserBack => executor.send_hotkey(&[0x12, 0x25]), // Alt + Left
        ActionId::BrowserForward => executor.send_hotkey(&[0x12, 0x27]), // Alt + Right
        ActionId::CloseTab => executor.send_hotkey(&[0x11, 0x57]),    // Ctrl + W
        ActionId::ReopenTab => executor.send_hotkey(&[0x11, 0x10, 0x54]), // Ctrl + Shift + T
        ActionId::PrevTab => executor.send_hotkey(&[0x11, 0x10, 0x09]), // Ctrl + Shift + Tab
        ActionId::NextTab => executor.send_hotkey(&[0x11, 0x09]),     // Ctrl + Tab
        ActionId::ScrollTop => executor.send_hotkey(&[0x24]),         // Home
        ActionId::ScrollBottom => executor.send_hotkey(&[0x23]),      // End
        ActionId::Copy => executor.send_hotkey(&[0x11, 0x43]),        // Ctrl + C
        ActionId::Paste => executor.send_hotkey(&[0x11, 0x56]),       // Ctrl + V
        ActionId::MinimizeWindow => executor.minimize_foreground_window(),
        ActionId::ToggleMaximizeWindow => executor.toggle_maximize_foreground_window(),
        ActionId::CloseWindow => executor.close_foreground_window(),
        ActionId::ToggleTopmost => executor.toggle_topmost_foreground_window(),
        ActionId::OpenSettings | ActionId::TogglePaused => Ok(()),
    }
}
