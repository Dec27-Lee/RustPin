pub mod clipboard;
pub mod dpi;
pub mod error;
pub mod hotkey;
pub mod instance;
pub mod memory;
pub mod monitor;
pub mod save;
pub mod tray;
pub mod window;

pub use clipboard::{
    read_clipboard_content, write_image_to_clipboard, write_text_to_clipboard, ClipboardContent,
};
pub use dpi::enable_per_monitor_v2;
pub use error::PlatformError;
pub use hotkey::{
    format_hotkey, is_capture_hotkey_id, parse_hotkey, HotKeyRegistration, ParsedHotKey,
    DEFAULT_CAPTURE_HOTKEY, DEFAULT_PIN_HOTKEY, DEFAULT_QUICK_COPY_HOTKEY,
    DEFAULT_TOGGLE_PINS_HOTKEY, DEFAULT_TRANSLATE_HOTKEY, HOTKEY_CAPTURE_EXTRA_BASE_ID,
    HOTKEY_CAPTURE_ID, HOTKEY_DELAYED_CAPTURE_ID, HOTKEY_PIN_ID, HOTKEY_QUICK_COPY_ID,
    HOTKEY_TOGGLE_PINS_ID, HOTKEY_TRANSLATE_ID, MAX_EXTRA_CAPTURE_HOTKEYS,
};
pub use instance::SingleInstance;
pub use memory::trim_working_set;
pub use monitor::enumerate_monitors;
pub use save::{
    local_datetime_stamp, pick_file_dialog, pick_folder_dialog, save_file_dialog,
    save_png_with_dialog,
};
pub use tray::{
    TrayIcon, CAPTURE_DELAY_SECONDS, CMD_CAPTURE, CMD_DELAYED_CAPTURE_BASE,
    CMD_DISABLE_UPDATE_NOTIFY, CMD_EXIT, CMD_HISTORY, CMD_IGNORE_UPDATE, CMD_PIN_CLIPBOARD,
    CMD_RECENT_COLOR_BASE, CMD_RESTORE_PIN, CMD_SETTINGS, CMD_TOGGLE_PINS, CMD_UNTHRU_PINS,
    CMD_UPDATE, WM_TRAY_ICON,
};
pub use window::{collect_window_elements, enumerate_visible_windows, SnapWindow};
