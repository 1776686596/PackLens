use std::sync::Arc;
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
        let adapter: Arc<dyn BoxedEnvironmentAdapter> = Arc::from(adapter);
        tasks.spawn(async move {
            let language = adapter.name().to_string();
            tracing::info!("scanning env: {language}");

            let rt_adapter = Arc::clone(&adapter);
            let rt_task = tokio::spawn(async move { rt_adapter.detect_runtimes_boxed().await });
            let vm_adapter = Arc::clone(&adapter);
            let vm_task =
                tokio::spawn(async move { vm_adapter.detect_version_managers_boxed().await });
            let pkg_adapter = Arc::clone(&adapter);
            let pkg_task =
                tokio::spawn(async move { pkg_adapter.list_global_packages_boxed().await });

            let rt_abort = rt_task.abort_handle();
            let vm_abort = vm_task.abort_handle();
            let pkg_abort = pkg_task.abort_handle();

            let fut = async {
                let runtimes = rt_task.await.unwrap_or_default();
                let version_managers = vm_task.await.unwrap_or_default();
                let global_packages = pkg_task.await.unwrap_or_default();
                (runtimes, version_managers, global_packages)
            };

            let Some((runtimes, version_managers, global_packages)) =
                child_token.run_until_cancelled(fut).await
            else {
                rt_abort.abort();
                vm_abort.abort();
                pkg_abort.abort();
                return None;
            };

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
