//! Compatibility re-exports of `SyncBackend` and `PackageManager` traits from `crate::adapters`.
pub use crate::adapters::{
    create_package_manager, create_sync_backend, ArgonAdapter, NonePackageManager, PackageManager,
    PackageSyncReport, PesdePackageManager, RojoAdapter, StudioScriptSyncAdapter, SyncBackend,
    SyncProcess, WallyPackageManager,
};
