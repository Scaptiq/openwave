pub mod actions;
pub mod app;
mod global_shortcuts;
pub mod i18n;
pub mod icons;
mod logging;
mod sound_shortcuts;
pub mod tray;
pub mod ui;

pub type Submit = std::rc::Rc<dyn Fn(openwave_runtime::controller::AppCommand)>;

pub use openwave_core::VERSION;
