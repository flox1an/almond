pub mod admin_moderation;
#[cfg(feature = "cashu")]
pub mod admin_wallet;
pub mod delete;
pub mod file_serving;
pub mod filter;
pub mod inventory;
pub mod list;
pub mod metrics;
pub mod report;
#[cfg(feature = "cashu")]
pub mod retain;
pub mod upload;
pub mod upstream;
pub mod wot;

// Re-export the main handler functions
pub use delete::delete_blob;
pub use file_serving::handle_file_request;
pub use filter::get_filter;
pub use inventory::get_inventory;
pub use list::list_blobs;
pub use metrics::get_metrics;
pub use report::report_blob;
pub use upload::{mirror_blob, patch_upload, upload_file};
pub use upstream::get_upstream;
pub use wot::get_wot;
