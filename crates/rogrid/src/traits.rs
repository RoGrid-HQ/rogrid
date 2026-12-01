//! Compatibility re-exports of `SyncBackend` and `PackageManager` traits from `crate::adapters`.
pub use crate::adapters::{
    ArgonAdapter, NonePackageManager, PackageManager, PackageSyncReport, PesdePackageManager,
    RojoAdapter, StudioScriptSyncAdapter, SyncBackend, SyncProcess, WallyPackageManager,
    create_package_manager, create_sync_backend,
};
