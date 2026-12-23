use tokio::task::JoinSet;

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

    scan_with_adapters(adapters, tx, token).await;
}

async fn scan_with_adapters(
    adapters: Vec<Box<dyn BoxedEnvironmentAdapter>>,
    tx: async_channel::Sender<EnvEvent>,
    token: tokio_util::sync::CancellationToken,
) {
    let mut tasks = JoinSet::new();

    for adapter in adapters {
        if token.is_cancelled() {
            tasks.abort_all();
            return;
        }
        let child_token = token.clone();
        tasks.spawn(async move {
            let language = adapter.name().to_string();
            tracing::info!("scanning env: {language}");

            let runtimes = adapter.detect_runtimes_boxed().await;
            if child_token.is_cancelled() {
                return None;
            }

            let version_managers = adapter.detect_version_managers_boxed().await;
            if child_token.is_cancelled() {
                return None;
            }

            let global_packages = adapter.list_global_packages_boxed().await;
            if child_token.is_cancelled() {
                return None;
            }

            Some(EnvEvent {
                language,
                runtimes,
                version_managers,
                global_packages,
            })
        });
    }

    while let Some(joined) = tasks.join_next().await {
        if token.is_cancelled() {
            tasks.abort_all();
            return;
        }
        let event = match joined {
            Ok(Some(event)) => event,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!("env scan join failed: {e}");
                continue;
            }
        };
        if tx.send(event).await.is_err() {
            tasks.abort_all();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::BoxFuture;
    use std::time::{Duration, Instant};

    struct SleepEnvAdapter {
        name: &'static str,
        delay_ms: u64,
    }

    impl BoxedEnvironmentAdapter for SleepEnvAdapter {
        fn name(&self) -> &'static str {
            self.name
        }

        fn detect_runtimes_boxed(&self) -> BoxFuture<'_, Vec<RuntimeInfo>> {
            let delay = self.delay_ms;
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                Vec::new()
            })
        }

        fn detect_version_managers_boxed(&self) -> BoxFuture<'_, Vec<VersionManagerInfo>> {
            Box::pin(async { Vec::new() })
        }

        fn list_global_packages_boxed(&self) -> BoxFuture<'_, Vec<GlobalPackageInfo>> {
            Box::pin(async { Vec::new() })
        }
    }

    #[test]
    fn environment_scan_runs_adapters_concurrently() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_time()
            .build()
            .expect("create tokio runtime");

        runtime.block_on(async {
            let started = Instant::now();
            let (tx, rx) = async_channel::bounded(8);
            let token = tokio_util::sync::CancellationToken::new();

            scan_with_adapters(
                vec![
                    Box::new(SleepEnvAdapter {
                        name: "a",
                        delay_ms: 200,
                    }),
                    Box::new(SleepEnvAdapter {
                        name: "b",
                        delay_ms: 200,
                    }),
                    Box::new(SleepEnvAdapter {
                        name: "c",
                        delay_ms: 200,
                    }),
                ],
                tx,
                token,
            )
            .await;

            let mut count = 0;
            while rx.recv().await.is_ok() {
                count += 1;
            }

            let elapsed = crate::util::elapsed_ms(&started);
            assert_eq!(count, 3);
            assert!(
                elapsed < 500,
                "expected concurrent env scan, elapsed={elapsed}ms"
            );
        });
    }
}
