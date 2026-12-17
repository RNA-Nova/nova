use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::poll;
use nova_exec_server::EnvironmentManager;
use nova_exec_server::EnvironmentReadyInfo;
use nova_exec_server::ExecServerError;
use nova_exec_server::NoiseChannelPublicKey;
use nova_exec_server::NoiseRendezvousConnectBundle;
use nova_exec_server::NoiseRendezvousConnectProvider;
use nova_exec_server_http_client::HttpClientFactory;
use nova_exec_server_http_client::OutboundProxyPolicy;
use pretty_assertions::assert_eq;

#[derive(Default)]
struct FailingNoiseConnectProvider {
    calls: AtomicUsize,
}

impl FailingNoiseConnectProvider {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

impl NoiseRendezvousConnectProvider for FailingNoiseConnectProvider {
    fn connect_bundle(
        &self,
        _: NoiseChannelPublicKey,
    ) -> BoxFuture<'_, Result<NoiseRendezvousConnectBundle, ExecServerError>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        async {
            Err(ExecServerError::Protocol(
                "test Noise provider called".to_string(),
            ))
        }
        .boxed()
    }
}

fn environment_manager_without_environments() -> EnvironmentManager {
    EnvironmentManager::without_environments(HttpClientFactory::new(
        OutboundProxyPolicy::ReqwestDefault,
    ))
}

fn ready_info(_root_id: &str, _environment_id: &str) -> anyhow::Result<EnvironmentReadyInfo> {
    // 能力根发现属于既定裁点；环境就绪生命周期与原测试保持一致。
    Ok(EnvironmentReadyInfo)
}

#[tokio::test]
async fn readiness_before_materialization_creates_the_stable_environment() -> anyhow::Result<()> {
    let manager = environment_manager_without_environments();
    let readiness_provider = Arc::new(FailingNoiseConnectProvider::default());
    let materialization_provider = Arc::new(FailingNoiseConnectProvider::default());
    let selected = ready_info("selected-root", "tools")?;

    let ready = manager
        .report_environment_provisioning_status(
            "tools".to_string(),
            Ok(selected.clone()),
            readiness_provider.clone(),
        )?
        .expect("readiness report should create the environment");
    let materialized = manager.materialize_pending_noise_environment(
        "tools".to_string(),
        materialization_provider.clone(),
    )?;

    assert!(Arc::ptr_eq(&ready, &materialized));
    assert_eq!(ready.last_ready_info().as_deref(), Some(&selected));
    let error = ready.wait_until_ready().await.unwrap_err();
    assert!(error.to_string().contains("test Noise provider called"));
    assert_eq!(readiness_provider.calls(), 1);
    assert_eq!(materialization_provider.calls(), 0);
    Ok(())
}

#[tokio::test]
async fn materialize_then_report_ready_reuses_the_pending_environment() -> anyhow::Result<()> {
    let manager = environment_manager_without_environments();
    let pending_provider = Arc::new(FailingNoiseConnectProvider::default());
    let pending = manager
        .materialize_pending_noise_environment("tools".to_string(), pending_provider.clone())?;
    assert_eq!(pending.last_ready_info(), None);
    let mut pending_readiness = Box::pin(pending.wait_until_ready());
    assert!(poll!(&mut pending_readiness).is_pending());
    let ready = manager
        .report_environment_provisioning_status(
            "tools".to_string(),
            Ok(ready_info("selected-root", "tools")?),
            Arc::new(FailingNoiseConnectProvider::default()),
        )?
        .expect("provisioning report should apply to the pending environment");

    assert!(Arc::ptr_eq(&pending, &ready));
    let error = pending_readiness.await.unwrap_err();
    assert!(error.to_string().contains("test Noise provider called"));
    assert_eq!(pending_provider.calls(), 1);
    Ok(())
}

#[tokio::test]
async fn ordinary_environment_ignores_provisioning_reports() -> anyhow::Result<()> {
    let manager = environment_manager_without_environments();
    manager.upsert_environment(
        "tools".to_string(),
        "ws://127.0.0.1:1".to_string(),
        Some(std::time::Duration::from_millis(1)),
    )?;
    let existing_environment = manager
        .get_environment("tools")
        .expect("existing environment");

    let reported = manager.report_environment_provisioning_status(
        "tools".to_string(),
        Ok(ready_info("selected-root", "tools")?),
        Arc::new(FailingNoiseConnectProvider::default()),
    )?;

    let current_environment = manager
        .get_environment("tools")
        .expect("current environment");
    assert!(Arc::ptr_eq(&existing_environment, &current_environment));
    assert!(reported.is_none());
    assert_eq!(existing_environment.last_ready_info(), None);
    Ok(())
}

#[tokio::test]
async fn failure_before_materialization_is_reported_without_connecting() -> anyhow::Result<()> {
    let manager = environment_manager_without_environments();
    let provider = Arc::new(FailingNoiseConnectProvider::default());

    let failed = manager
        .report_environment_provisioning_status(
            "tools".to_string(),
            Err("provisioning failed".to_string()),
            provider.clone(),
        )?
        .expect("failure report should create the environment");
    let materialized = manager.materialize_pending_noise_environment(
        "tools".to_string(),
        Arc::new(FailingNoiseConnectProvider::default()),
    )?;

    assert!(Arc::ptr_eq(&failed, &materialized));
    assert_eq!(
        failed.status().await,
        nova_exec_server::EnvironmentObservedStatus::Disconnected {
            error: "environment unavailable: provisioning failed".to_string(),
        }
    );
    let error = failed.wait_until_ready().await.unwrap_err();
    assert!(error.to_string().ends_with("provisioning failed"));
    assert!(failed.startup_finished());
    assert_eq!(provider.calls(), 0);
    Ok(())
}

#[tokio::test]
async fn failure_releases_the_existing_pending_environment_without_connecting() -> anyhow::Result<()>
{
    let manager = environment_manager_without_environments();
    let provider = Arc::new(FailingNoiseConnectProvider::default());
    let pending =
        manager.materialize_pending_noise_environment("tools".to_string(), provider.clone())?;

    let reported = manager
        .report_environment_provisioning_status(
            "tools".to_string(),
            Err("provisioning failed".to_string()),
            provider.clone(),
        )?
        .expect("failure report should apply to the pending environment");

    assert!(Arc::ptr_eq(&pending, &reported));
    let error = pending.wait_until_ready().await.unwrap_err();
    assert!(error.to_string().ends_with("provisioning failed"));
    assert_eq!(provider.calls(), 0);
    Ok(())
}

#[tokio::test]
async fn repeated_failure_preserves_the_first_error_until_ready() -> anyhow::Result<()> {
    let manager = environment_manager_without_environments();
    let provider = Arc::new(FailingNoiseConnectProvider::default());
    let failed = manager
        .report_environment_provisioning_status(
            "tools".to_string(),
            Err("first failure".to_string()),
            provider.clone(),
        )?
        .expect("failure report should create the environment");

    let repeated = manager
        .report_environment_provisioning_status(
            "tools".to_string(),
            Err("different failure".to_string()),
            provider.clone(),
        )?
        .expect("repeated failure should be idempotent");
    assert!(Arc::ptr_eq(&failed, &repeated));

    let error = failed.wait_until_ready().await.unwrap_err();
    assert!(error.to_string().ends_with("first failure"));
    assert_eq!(provider.calls(), 0);
    // 上游此处用"能力根 environment_id 不匹配"的 ready 报告断言拒绝语义；
    // 能力根发现属既定裁点，Nova 的 ready 报告无该校验面，故不迁移该段。
    let selected = ready_info("selected-root", "tools")?;
    let ready = manager
        .report_environment_provisioning_status(
            "tools".to_string(),
            Ok(selected.clone()),
            provider.clone(),
        )?
        .expect("successful provisioning should recover the same environment");
    assert!(Arc::ptr_eq(&failed, &ready));
    assert_eq!(failed.last_ready_info().as_deref(), Some(&selected));
    let error = failed.wait_until_ready().await.unwrap_err();
    assert!(error.to_string().contains("test Noise provider called"));
    assert_eq!(provider.calls(), 1);
    Ok(())
}

#[tokio::test]
async fn ready_environment_rejects_a_later_failure() -> anyhow::Result<()> {
    let manager = environment_manager_without_environments();
    let provider = Arc::new(FailingNoiseConnectProvider::default());
    let ready = manager
        .report_environment_provisioning_status(
            "tools".to_string(),
            Ok(ready_info("selected-root", "tools")?),
            provider.clone(),
        )?
        .expect("ready report should create the environment");

    let error = manager
        .report_environment_provisioning_status(
            "tools".to_string(),
            Err("late failure".to_string()),
            provider,
        )
        .unwrap_err();

    assert!(error.to_string().contains("already ready"));
    assert!(ready.last_ready_info().is_some());
    Ok(())
}

#[tokio::test]
async fn existing_environment_accepts_matching_readiness() -> anyhow::Result<()> {
    let manager = environment_manager_without_environments();
    let provider = Arc::new(FailingNoiseConnectProvider::default());
    let ready_info = ready_info("selected-root", "tools")?;

    let environment = manager
        .report_environment_provisioning_status(
            "tools".to_string(),
            Ok(ready_info.clone()),
            provider.clone(),
        )?
        .expect("readiness report should create the environment");
    manager.report_environment_provisioning_status(
        "tools".to_string(),
        Ok(ready_info.clone()),
        provider,
    )?;
    assert_eq!(environment.last_ready_info().as_deref(), Some(&ready_info));
    Ok(())
}

#[tokio::test]
async fn existing_environment_overwrites_reported_readiness() -> anyhow::Result<()> {
    let manager = environment_manager_without_environments();
    let provider = Arc::new(FailingNoiseConnectProvider::default());
    let environment = manager
        .report_environment_provisioning_status(
            "tools".to_string(),
            Ok(ready_info("selected-root", "tools")?),
            provider.clone(),
        )?
        .expect("readiness report should create the environment");

    let updated_ready_info = ready_info("different-root", "tools")?;
    manager.report_environment_provisioning_status(
        "tools".to_string(),
        Ok(updated_ready_info.clone()),
        provider,
    )?;
    assert_eq!(
        environment.last_ready_info().as_deref(),
        Some(&updated_ready_info)
    );
    assert!(Arc::ptr_eq(
        &environment,
        &manager.get_environment("tools").expect("environment")
    ));
    Ok(())
}

#[tokio::test]
async fn last_ready_info_preserves_snapshots_through_replacement_and_clear() -> anyhow::Result<()> {
    let manager = environment_manager_without_environments();
    let provider = Arc::new(FailingNoiseConnectProvider::default());
    let selected = ready_info("selected-root", "tools")?;
    let environment = manager
        .report_environment_provisioning_status(
            "tools".to_string(),
            Ok(selected.clone()),
            provider.clone(),
        )?
        .expect("readiness report should create the environment");
    let snapshot = environment.last_ready_info();
    assert_eq!(snapshot.as_deref(), Some(&selected));

    for replacement in [
        ready_info("different-root", "tools")?,
        EnvironmentReadyInfo::default(),
    ] {
        manager.report_environment_provisioning_status(
            "tools".to_string(),
            Ok(replacement.clone()),
            provider.clone(),
        )?;
        assert_eq!(environment.last_ready_info().as_deref(), Some(&replacement));
        assert_eq!(snapshot.as_deref(), Some(&selected));
    }

    // 上游此处用"能力根 environment_id 不匹配"的 ready 报告断言拒绝语义；
    // 能力根发现属既定裁点，Nova 的 ready 报告无该校验面，故不迁移该段。
    assert_eq!(provider.calls(), 0);
    Ok(())
}

// 上游 invalid_ready_report_fails_the_provisioning_gate 整例测试
// validate_environment_ready_info 对能力根 environment_id 不匹配的拒绝语义；
// 能力根发现属既定裁点，Nova 无该校验面，整例不迁移（对位 CODEX_UPSTREAM.md
// 裁点记录）。

#[tokio::test]
async fn duplicate_materialization_reuses_the_pending_environment() -> anyhow::Result<()> {
    let manager = environment_manager_without_environments();
    let provider = Arc::new(FailingNoiseConnectProvider::default());
    let environment =
        manager.materialize_pending_noise_environment("tools".to_string(), provider.clone())?;
    let replacement_provider = Arc::new(FailingNoiseConnectProvider::default());

    let current = manager
        .materialize_pending_noise_environment("tools".to_string(), replacement_provider.clone())?;
    assert!(Arc::ptr_eq(&environment, &current));
    assert_eq!(provider.calls(), 0);
    assert_eq!(replacement_provider.calls(), 0);
    Ok(())
}

#[tokio::test]
async fn deferred_materialization_conflicts_with_an_existing_ordinary_environment()
-> anyhow::Result<()> {
    let manager = environment_manager_without_environments();
    manager.upsert_environment(
        "tools".to_string(),
        "ws://127.0.0.1:1".to_string(),
        Some(std::time::Duration::from_millis(1)),
    )?;
    let existing_environment = manager.get_environment("tools").expect("environment");
    let deferred_provider = Arc::new(FailingNoiseConnectProvider::default());

    let error = manager
        .materialize_pending_noise_environment("tools".to_string(), deferred_provider.clone())
        .unwrap_err();

    assert!(matches!(
        error,
        ExecServerError::ProvisioningModeConflict { environment_id }
            if environment_id == "tools"
    ));
    let current_environment = manager
        .get_environment("tools")
        .expect("ordinary environment should remain registered");
    assert!(Arc::ptr_eq(&existing_environment, &current_environment));
    assert_eq!(deferred_provider.calls(), 0);
    Ok(())
}
