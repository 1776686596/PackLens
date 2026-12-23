use crate::adapters::java_env::JavaEnvAdapter;
use crate::adapters::node_env::NodeEnvAdapter;
use crate::adapters::python_env::PythonEnvAdapter;
use crate::adapters::rust_env::RustEnvAdapter;
use crate::adapters::BoxedEnvironmentAdapter;
use crate::models::{GlobalPackageInfo, RuntimeInfo, VersionManagerInfo};

pub struct EnvEvent {
    pub language: String,
    pub runtimes: Vec<RuntimeInfo>,
    pub version_managers: Vec<VersionManagerInfo>,
    pub global_packages: Vec<GlobalPackageInfo>,
}

pub async fn scan_all(
    tx: async_channel::Sender<EnvEvent>,
    token: tokio_util::sync::CancellationToken,
) {
    let adapters: Vec<Box<dyn BoxedEnvironmentAdapter>> = vec![
        Box::new(PythonEnvAdapter),
        Box::new(NodeEnvAdapter),
        Box::new(RustEnvAdapter),
        Box::new(JavaEnvAdapter),
    ];

    for adapter in &adapters {
        if token.is_cancelled() {
            return;
        }

        tracing::info!("scanning env: {}", adapter.name());

        let runtimes = adapter.detect_runtimes_boxed().await;
        if token.is_cancelled() {
            return;
        }

        let version_managers = adapter.detect_version_managers_boxed().await;
        if token.is_cancelled() {
            return;
        }

        let global_packages = adapter.list_global_packages_boxed().await;
        if token.is_cancelled() {
            return;
        }

        let event = EnvEvent {
            language: adapter.name().to_string(),
            runtimes,
            version_managers,
            global_packages,
        };

        if tx.send(event).await.is_err() {
            return;
        }
    }
}
