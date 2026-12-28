//! Platform independent core of the `perry` tray app: everything here is plain
//! data and can be tested without a UI.

pub mod backoff;
pub mod control;
pub mod firewall;
pub mod icon;
pub mod menu;
pub mod menu_text;
pub mod orphan;
pub mod paths;
pub mod permissions;
pub mod powershell;
pub mod run_value;
pub mod settings;
pub mod state;
pub mod uac_helper;
pub mod usb_driver;
pub mod virtual_camera;
