//! Read-boundary evidence is independent of delivery confirmation.
pub mod cases;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod chat;
pub mod controls;
mod ack_claim;
pub mod delivery;
pub mod documents;
pub mod reader_data;
pub mod reader_roles;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod desktop;
pub mod fingerprint;
pub mod journal;
pub mod layout;
pub mod ledger;
pub mod locator;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod navigation;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod photo_intake;
pub mod pixels;
pub mod queue;
pub mod receipts;
pub mod record_cards;
pub mod read_anchor;
mod read_quote;
#[cfg(all(windows,feature="native-ocr"))]
pub mod reader;
#[cfg(all(windows,feature="native-ocr"))]
pub mod writing_followup;
#[cfg(all(windows,feature="native-ocr"))]
pub mod kernel;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod records;
#[cfg(all(windows, feature = "native-ocr"))]
pub mod sidebar;
pub mod state;
#[cfg(windows)]
pub mod wecom;
pub mod window_size;
