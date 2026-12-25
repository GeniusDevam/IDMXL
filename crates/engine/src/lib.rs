mod adaptive;
pub mod application;
pub mod browser;
pub mod capture;
pub mod engine;
pub mod everyday;
mod fault;
mod hash;
pub mod management;
pub mod manifests;
pub mod media;
mod media_helper;
mod media_pages;
mod media_proxy;
mod media_segments;
pub mod model;
pub mod network;
mod performance;
pub mod platform;
mod recovery;
pub mod request_context;
pub mod scheduler;
mod small_http;
mod storage;
pub mod store;
pub mod torrent;
pub mod transport;
pub mod updates;
mod verification;
pub mod workflows;

pub use engine::{Engine, RunOptions};
pub use model::{AddJob, JobPolicy, JobView};
pub use store::Store;
pub use workflows::{FolderSettings, LinkBatch, QueueWindow};

pub fn capabilities() -> serde_json::Value {
    let version = curl::Version::get();
    serde_json::json!({
        "app":"IDMXL","version":env!("CARGO_PKG_VERSION"),"milestone":"Everyday downloads and scoped media release candidate",
        "libcurl":version.version(),"tls":version.ssl_version(),"http2":version.feature_http2(),
        "zlib":version.libz_version(),"nghttp2":version.nghttp2_version(),"sqlite":rusqlite::version(),
        "protocols":version.protocols().collect::<Vec<_>>(),
        "credential_storage":if cfg!(windows){"Windows DPAPI"}else{"fixture build: public URLs only"},
        "extent_bytes":"1048576","maximum_connections":8,"adaptive_parallelism":true,
        "range_requests":"1-128 MiB leases, 1 MiB recovery blocks, slow tails split between connections",
        "range_validators":["strong ETag","strong Last-Modified"],"maximum_active_downloads":store::MAX_ACTIVE_DOWNLOADS,
        "checkpoint_batch_bytes":"8388608","checkpoint_interval_ms":500,
        "large_file_checkpoint_batch_bytes":"33554432","large_file_checkpoint_interval_ms":2000,
        "background_storage":true,"storage_queue_bytes":"16777216",
        "overlapped_sha256":true,"performance_diagnostics":true,
        "adaptive_scope":"saved desktop/queue policy and explicit CLI opt-in; uncapped conditional ranges only",
        "production_ready":false
    })
}
