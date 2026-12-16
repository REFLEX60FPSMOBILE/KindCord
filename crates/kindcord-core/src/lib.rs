//! KindCord core: the Rust rewrite of Vencord's plugin runtime.
//!
//! Vencord hooks Discord's JavaScript bundle, which only exists in the
//! Electron client. Discord Phoenix is a native Rust (GPUI) client with no
//! JavaScript, so KindCord hooks the two stable, data-level surfaces both
//! clients share:
//!
//! - outgoing Discord REST API requests,
//! - Gateway payloads (dispatch events from Discord, payloads sent by the client).
//!
//! The proxy crate feeds those events to this runtime; the plugins crate
//! contains the ported Vencord plugins.

pub mod events;
pub mod input;
pub mod manager;
pub mod multipart;
pub mod paths;
pub mod plugin;
pub mod settings;

pub use events::{GatewayEvent, LocalResponse, MessageWrite, RestRequest, Verdict};
pub use manager::{DispatchOutcome, GatewayOutcome, PluginManager};
pub use input::{clear_shift, set_shift_held, shift_held};
pub use plugin::{Plugin, PluginEnv, PluginMeta};
pub use settings::{ImportReport, Settings, SettingsError};
