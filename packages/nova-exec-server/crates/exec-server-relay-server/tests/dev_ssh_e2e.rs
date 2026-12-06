use std::time::Duration;

use anyhow::Context as _;
use futures::SinkExt as _;
use http::HeaderValue;
use http::header::AUTHORIZATION;
use nova_exec_server_relay_server::DevSshClientConfig;
use nova_exec_server_relay_server::DevSshNodeConfig;
use nova_exec_server_relay_server::DevSshRouter;
use nova_exec_server_relay_server::Registry;
use nova_exec_server_relay_server::RelayServerConfig;
use nova_exec_server_relay_server::RendezvousRouter;
use nova_exec_server_relay_server::run_dev_ssh_node;
use nova_exec_server_relay_server::run_dev_ssh_tcp;
use nova_exec_server_relay_server::server::build_router_with_dev_ssh;
use tokio::io::AsyncReadExt as _;
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dev_ssh_routes_real_bytes_between_multiple_clients_and_revokes_cleanly()
-> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(30), dev_ssh_scenario())
        .await
        .context("dev-ssh E2E exceeded 30s")?
}

async fn dev_ssh_scenario() -> anyhow::Result<()> {
    let target = TcpListener::bind("127.0.0.1:0").await?;
    let target_address = target.local_addr()?;
    let target_task = tokio::spawn(async move {
        let mut connections = Vec::new();
        for _ in 0..2 {
            let (mut socket, _) = target.accept().await?;
            connections.push(tokio::spawn(async move {
                let mut buffer = [0_u8; 16 * 1024];
                loop {
                    let size = socket.read(&mut buffer).await?;
                    if size == 0 {
                        return anyhow::Ok(());
                    }
                    socket.write_all(&buffer[..size]).await?;
                }
            }));
        }
        for connection in connections {
            connection.await??;
        }
        anyhow::Ok(())
    });

    let directory = tempfile::tempdir()?;
    let registry = Registry::open(directory.path().join("registry.sqlite3"))?;
    let tokens = registry
        .enroll_dev_ssh("windows-dev".to_string(), "tenant-a".to_string())
        .await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let dev_router = DevSshRouter::default();
    let app = build_router_with_dev_ssh(
        RelayServerConfig {
            listen: address,
            database_path: directory.path().join("unused.sqlite3"),
            public_url: None,
            authorization_check_interval: Duration::from_millis(50),
            dev_ssh_ping_interval: Duration::from_secs(15),
            dev_ssh_idle_timeout: Duration::from_secs(45),
        },
        registry.clone(),
        RendezvousRouter::default(),
        dev_router.clone(),
    );
    let server_task = tokio::spawn(async move {
        axum::serve(listener, app).await?;
        anyhow::Ok(())
    });
    let registry_url = format!("http://{address}");
    let node_task = tokio::spawn(run_dev_ssh_node(DevSshNodeConfig::new(
        registry_url.clone(),
        "windows-dev".to_string(),
        tokens.node_token.clone(),
        target_address,
    )?));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !dev_router.node_online("windows-dev") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("dev-ssh node did not become online")?;

    eprintln!("dev-ssh E2E: invalid client");
    let bad_client = DevSshClientConfig::new(
        registry_url.clone(),
        "windows-dev".to_string(),
        "wrong-client-token".to_string(),
    );
    assert!(
        exercise_client(bad_client, b"must-not-connect")
            .await
            .is_err(),
        "an invalid client token must fail before opening the target"
    );

    eprintln!("dev-ssh E2E: valid clients");
    let client = || {
        DevSshClientConfig::new(
            registry_url.clone(),
            "windows-dev".to_string(),
            tokens.client_token.clone(),
        )
    };
    exercise_client(client(), b"first-ssh-ciphertext").await?;
    exercise_client(client(), b"second-ssh-ciphertext").await?;

    eprintln!("dev-ssh E2E: duplicate node");
    let second_node = tokio::time::timeout(
        Duration::from_secs(5),
        run_dev_ssh_node(DevSshNodeConfig::new(
            registry_url.clone(),
            "windows-dev".to_string(),
            tokens.node_token,
            target_address,
        )?),
    )
    .await
    .context("duplicate node did not settle")?;
    assert!(
        second_node.is_err(),
        "only one dev-ssh node may own an environment"
    );

    eprintln!("dev-ssh E2E: revocation");
    assert!(registry.revoke_dev_ssh("windows-dev".to_string()).await?);
    let node_result = tokio::time::timeout(Duration::from_secs(2), node_task)
        .await
        .context("revocation did not disconnect the active node")??;
    assert!(
        node_result.is_err(),
        "a revoked node must fail its reconnect attempt"
    );
    assert!(
        exercise_client(client(), b"revoked").await.is_err(),
        "revoked client tokens must not create new streams"
    );

    eprintln!("dev-ssh E2E: target drain");
    target_task.await??;
    server_task.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_dev_ssh_node_expires_and_allows_replacement() -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(10), stale_node_scenario())
        .await
        .context("dev-ssh stale-node test exceeded 10s")?
}

async fn stale_node_scenario() -> anyhow::Result<()> {
    let target = TcpListener::bind("127.0.0.1:0").await?;
    let target_address = target.local_addr()?;
    let target_task = tokio::spawn(async move {
        let (mut socket, _) = target.accept().await?;
        let mut buffer = [0_u8; 16 * 1024];
        loop {
            let size = socket.read(&mut buffer).await?;
            if size == 0 {
                return anyhow::Ok(());
            }
            socket.write_all(&buffer[..size]).await?;
        }
    });

    let directory = tempfile::tempdir()?;
    let registry = Registry::open(directory.path().join("registry.sqlite3"))?;
    let tokens = registry
        .enroll_dev_ssh("windows-dev".to_string(), "tenant-a".to_string())
        .await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let dev_router = DevSshRouter::default();
    let app = build_router_with_dev_ssh(
        RelayServerConfig {
            listen: address,
            database_path: directory.path().join("unused.sqlite3"),
            public_url: None,
            authorization_check_interval: Duration::from_millis(25),
            dev_ssh_ping_interval: Duration::from_millis(20),
            dev_ssh_idle_timeout: Duration::from_millis(80),
        },
        registry.clone(),
        RendezvousRouter::default(),
        dev_router.clone(),
    );
    let server_task = tokio::spawn(async move {
        axum::serve(listener, app).await?;
        anyhow::Ok(())
    });

    // 保持 WebSocket 打开但不读取任何帧，模拟进程消失后留下的僵尸节点。
    let mut stale_request = format!("ws://{address}/v1/dev-ssh/node?environment_id=windows-dev")
        .into_client_request()?;
    stale_request.headers_mut().insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", tokens.node_token))?,
    );
    let (stale_socket, _) = connect_async(stale_request).await?;
    tokio::time::timeout(Duration::from_secs(2), async {
        while !dev_router.node_online("windows-dev") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("stale dev-ssh node did not become online")?;

    let registry_url = format!("http://{address}");
    let duplicate = tokio::time::timeout(
        Duration::from_secs(2),
        run_dev_ssh_node(DevSshNodeConfig::new(
            registry_url.clone(),
            "windows-dev".to_string(),
            tokens.node_token.clone(),
            target_address,
        )?),
    )
    .await
    .context("duplicate node did not fail fast")?;
    assert!(
        duplicate.is_err(),
        "an online node still owns the environment"
    );

    tokio::time::timeout(Duration::from_secs(2), async {
        while dev_router.node_online("windows-dev") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("stale dev-ssh node was not evicted")?;
    drop(stale_socket);

    let replacement_task = tokio::spawn(run_dev_ssh_node(DevSshNodeConfig::new(
        registry_url.clone(),
        "windows-dev".to_string(),
        tokens.node_token,
        target_address,
    )?));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !dev_router.node_online("windows-dev") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("replacement dev-ssh node did not become online")?;
    exercise_client(
        DevSshClientConfig::new(registry_url, "windows-dev".to_string(), tokens.client_token),
        b"after-stale-node",
    )
    .await?;

    assert!(registry.revoke_dev_ssh("windows-dev".to_string()).await?);
    let replacement_result = tokio::time::timeout(Duration::from_secs(2), replacement_task)
        .await
        .context("revocation did not disconnect the replacement node")??;
    assert!(
        replacement_result.is_err(),
        "a revoked replacement node must fail its reconnect attempt"
    );
    target_task.await??;
    server_task.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dev_ssh_node_reconnects_after_first_session_error() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (connected_tx, mut connected_rx) = mpsc::channel(2);
    let server_task = tokio::spawn(async move {
        for attempt in 0..2 {
            let (stream, _) = listener.accept().await?;
            let mut socket = accept_async(stream).await?;
            if attempt == 0 {
                socket.send(Message::Binary(vec![0xff].into())).await?;
            } else {
                socket.send(Message::Close(None)).await?;
            }
            connected_tx.send(()).await?;
        }
        anyhow::Ok(())
    });

    let node_task = tokio::spawn(run_dev_ssh_node(DevSshNodeConfig::new(
        format!("http://{address}"),
        "windows-dev".to_string(),
        "test-node-token".to_string(),
        "127.0.0.1:22".parse()?,
    )?));

    tokio::time::timeout(Duration::from_secs(5), async {
        connected_rx.recv().await;
        connected_rx.recv().await;
    })
    .await
    .context("dev-ssh node did not reconnect after a session error")?;

    node_task.abort();
    server_task.abort();
    Ok(())
}

async fn exercise_client(config: DevSshClientConfig, payload: &[u8]) -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (connecting, accepted) = tokio::join!(TcpStream::connect(address), listener.accept());
    let local = connecting?;
    let (socket, _) = accepted?;
    let mut client_task = tokio::spawn(run_dev_ssh_tcp(config, socket));
    let (mut reader, mut writer) = local.into_split();
    writer.write_all(payload).await?;
    let mut response = vec![0_u8; payload.len()];
    tokio::select! {
        read = tokio::time::timeout(Duration::from_secs(5), reader.read_exact(&mut response)) => {
            read.context("dev-ssh response timed out")??;
        }
        result = &mut client_task => {
            match result {
                Ok(Ok(())) => anyhow::bail!("dev-ssh client closed before the response"),
                Ok(Err(error)) => return Err(error.context("dev-ssh client failed before the response")),
                Err(error) => return Err(error.into()),
            }
        }
    }
    assert_eq!(response, payload);
    writer.shutdown().await?;
    tokio::time::timeout(Duration::from_secs(5), client_task)
        .await
        .context("dev-ssh client did not close")???;
    Ok(())
}
