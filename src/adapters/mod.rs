use std::future::Future;
use std::pin::Pin;

use crate::models::{
    AdapterResult, CacheInfo, CleanupSuggestion, GlobalPackageInfo, Package, RuntimeInfo,
    VersionManagerInfo,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait PackageAdapter: Send + Sync {
    fn name(&self) -> &str;
    fn is_available(&self) -> bool;
    fn list_packages(&self) -> impl Future<Output = AdapterResult<Package>> + Send;
}

pub trait BoxedPackageAdapter: Send + Sync {
    fn name(&self) -> &str;
    fn is_available(&self) -> bool;
    fn list_packages_boxed(&self) -> BoxFuture<'_, AdapterResult<Package>>;
}

impl<T: PackageAdapter> BoxedPackageAdapter for T {
    fn name(&self) -> &str {
        PackageAdapter::name(self)
    }

    fn is_available(&self) -> bool {
        PackageAdapter::is_available(self)
    }

    fn list_packages_boxed(&self) -> BoxFuture<'_, AdapterResult<Package>> {
        Box::pin(self.list_packages())
    }
}

pub trait EnvironmentAdapter: Send + Sync {
    fn name(&self) -> &str;
    fn detect_runtimes(&self) -> impl Future<Output = Vec<RuntimeInfo>> + Send;
    fn detect_version_managers(&self) -> impl Future<Output = Vec<VersionManagerInfo>> + Send;
    fn list_global_packages(&self) -> impl Future<Output = Vec<GlobalPackageInfo>> + Send;
}

pub trait BoxedEnvironmentAdapter: Send + Sync {
    fn name(&self) -> &str;
    fn detect_runtimes_boxed(&self) -> BoxFuture<'_, Vec<RuntimeInfo>>;
    fn detect_version_managers_boxed(&self) -> BoxFuture<'_, Vec<VersionManagerInfo>>;
    fn list_global_packages_boxed(&self) -> BoxFuture<'_, Vec<GlobalPackageInfo>>;
}

impl<T: EnvironmentAdapter> BoxedEnvironmentAdapter for T {
    fn name(&self) -> &str {
        EnvironmentAdapter::name(self)
    }

    fn detect_runtimes_boxed(&self) -> BoxFuture<'_, Vec<RuntimeInfo>> {
        Box::pin(self.detect_runtimes())
    }

    fn detect_version_managers_boxed(&self) -> BoxFuture<'_, Vec<VersionManagerInfo>> {
        Box::pin(self.detect_version_managers())
    }

    fn list_global_packages_boxed(&self) -> BoxFuture<'_, Vec<GlobalPackageInfo>> {
        Box::pin(self.list_global_packages())
    }
}

pub trait CacheAdapter: Send + Sync {
    fn name(&self) -> &str;
    fn list_caches(&self) -> impl Future<Output = Vec<CacheInfo>> + Send;
    fn suggest_cleanups(&self) -> impl Future<Output = Vec<CleanupSuggestion>> + Send;
}

pub trait BoxedCacheAdapter: Send + Sync {
    fn name(&self) -> &str;
    fn list_caches_boxed(&self) -> BoxFuture<'_, Vec<CacheInfo>>;
    fn suggest_cleanups_boxed(&self) -> BoxFuture<'_, Vec<CleanupSuggestion>>;
}

impl<T: CacheAdapter> BoxedCacheAdapter for T {
    fn name(&self) -> &str {
        CacheAdapter::name(self)
    }

    fn list_caches_boxed(&self) -> BoxFuture<'_, Vec<CacheInfo>> {
        Box::pin(self.list_caches())
    }

    fn suggest_cleanups_boxed(&self) -> BoxFuture<'_, Vec<CleanupSuggestion>> {
        Box::pin(self.suggest_cleanups())
    }
}

pub mod apt;
pub mod cache;
pub mod desktop_file;
pub mod flatpak;
pub mod java_env;
pub mod node_env;
pub mod python_env;
pub mod rust_env;
pub mod snap;
pub mod util;
