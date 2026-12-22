pub mod drafts;
pub mod fs_service;
pub mod link_policy;
pub mod pdf_service;
pub mod update_service;

pub use fs_service::*;
pub use link_policy::*;
pub use pdf_service::*;
pub use update_service::*;

/// Seconds since the Unix epoch.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
