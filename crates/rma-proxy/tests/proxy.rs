//! End-to-end: client → rma-proxy → fake upstream, with a real daemon recording usage.

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use rma_core::protocol::{GainQuery, LedgerPre, Op, UsageGain};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SSE: &str = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"usage\":{\"input_tokens\":21,\"cache_creation_input_tokens\":100,\"cache_read_input_tokens\":5000,\"output_tokens\":1}}}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":42}}\n\n\
event: message_stop\n\
data: {\"type\":\"message_stop\"}\n\n";

#[derive(Default, Clone)]
struct Seen {
    body: Vec<u8>,
    api_key: Option<String>,
    accept_encoding: Option<String>,
    path: String,
}

/// Fake Anthropic API: records the request, answers with a fixed SSE stream.
async fn fake_upstream(seen: Arc<Mutex<Seen>>) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            let seen = seen.clone();
            tokio::spawn(async move {
                let svc = hyper::service::service_fn(
                    move |req: hyper::Request<hyper::body::Incoming>| {
                        let seen = seen.clone();
                        async move {
                            let h = |k: &str| {
                                req.headers()
                                    .get(k)
                                    .and_then(|v| v.to_str().ok())
                                    .map(String::from)
                            };
                            let (api_key, ae) = (h("x-api-key"), h("accept-encoding"));
                            let path = req.uri().to_string();
                            let body = req.into_body().collect().await.unwrap().to_bytes();
                            *seen.lock().unwrap() = Seen {
                                body: body.to_vec(),
                                api_key,
                                accept_encoding: ae,
                                path,
                            };
                            Ok::<_, Infallible>(
                                hyper::Response::builder()
                                    .header("content-type", "text/event-stream")
                                    .body(Full::new(Bytes::from(SSE)))
                                    .unwrap(),
                            )
                        }
                    },
                );
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(s), svc)
                    .await;
            });
        }
    });
    format!("http://{addr}")
}

fn request_body(dup: &str) -> serde_json::Value {
    serde_json::json!({
        "model": "claude-sonnet-5-5",
        "stream": true,
        "max_tokens": 100,
        "messages": [
            {"role": "user", "content": "explore"},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "tu_a", "name": "Read", "input": {"file_path": "/r/src/lib.rs"}}]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "tu_a", "content": dup}]},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "tu_b", "name": "Read", "input": {"file_path": "/r/src/lib.rs"}}]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "tu_b", "content": dup}]}
        ]
    })
}

#[test]
fn proxy_forwards_records_usage_and_applies_opt_in_transforms() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("rma");
    std::fs::create_dir_all(&home).unwrap();
    // One test function: these variables are process-wide.
    std::env::set_var("RMA_HOME", &home);
    std::env::set_var("RMA_SOCKET", home.join("rmad.sock"));
    std::env::set_var("RMA_CONFIG", home.join("config.toml"));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let opts = rma_daemon::DaemonOptions {
        socket: home.join("rmad.sock"),
        lock: home.join("rmad.lock"),
        db: home.join("rma.db"),
        idle_timeout: None,
        retention_days: 0,
        limits: Default::default(),
    };
    rt.spawn(rma_daemon::serve(opts));
    let client = rma_core::client::Client::new(home.join("rmad.sock"), Duration::from_secs(2));
    for _ in 0..100 {
        if client.ping() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // The subagent's Read is in the ledger: that's how requests are attributed.
    let pre = LedgerPre {
        ts_ms: 1,
        session_id: "sess".into(),
        agent: "agent-x".into(),
        agent_type: Some("Explore".into()),
        tool_use_id: "tu_b".into(),
        tool_name: "Read".into(),
        cwd: Some("/r".into()),
        cache_status: "bypass".into(),
        ..Default::default()
    };
    assert!(client.call(Op::LedgerPre(pre)).unwrap().ok);

    let seen = Arc::new(Mutex::new(Seen::default()));
    let upstream = rt.block_on(fake_upstream(seen.clone()));
    let big = "fn main() {}\n".repeat(200);

    let start_proxy = |dedup: bool, route: bool| {
        let mut cfg = rma_core::Config::default();
        cfg.daemon.autostart = false;
        cfg.proxy.upstream = upstream.clone();
        cfg.proxy.dedup_tool_results = dedup;
        if route {
            cfg.proxy
                .route
                .insert("Explore".into(), "claude-haiku-5-5".into());
        }
        rt.block_on(async {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap();
            tokio::spawn(rma_proxy::serve(l, cfg));
            format!("http://{addr}")
        })
    };
    let send = |base: &str, body: &serde_json::Value| -> Vec<u8> {
        rt.block_on(async {
            let r = reqwest::Client::new()
                .post(format!("{base}/v1/messages?beta=true"))
                .header("x-api-key", "sk-test")
                .header("accept-encoding", "gzip")
                .body(serde_json::to_vec(body).unwrap())
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            r.bytes().await.unwrap().to_vec()
        })
    };
    let usage = || -> Vec<UsageGain> {
        let r = client.call(Op::ProxyGain(GainQuery::default())).unwrap();
        serde_json::from_value(r.data).unwrap()
    };
    let wait_requests = |n: u64| {
        for _ in 0..200 {
            if usage().iter().map(|u| u.requests).sum::<u64>() >= n {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("usage not recorded");
    };

    // P1: observe only. Bytes unchanged both ways, credentials forwarded.
    let plain = start_proxy(false, false);
    let body = request_body(&big);
    let raw = serde_json::to_vec(&body).unwrap();
    let out = send(&plain, &body);
    assert_eq!(out, SSE.as_bytes(), "response streamed unchanged");
    let s = seen.lock().unwrap().clone();
    assert_eq!(s.body, raw, "request forwarded byte for byte");
    assert_eq!(s.api_key.as_deref(), Some("sk-test"));
    assert_eq!(s.accept_encoding.as_deref(), Some("identity"));
    assert_eq!(s.path, "/v1/messages?beta=true");
    wait_requests(1);
    let u = usage();
    assert_eq!(u.len(), 1);
    assert_eq!(u[0].agent.as_deref(), Some("agent-x"));
    assert_eq!(u[0].agent_type.as_deref(), Some("Explore"));
    assert_eq!(
        (
            u[0].input_tokens,
            u[0].cache_creation_tokens,
            u[0].cache_read_tokens,
            u[0].output_tokens
        ),
        (21, 100, 5000, 42)
    );

    // P2 + P5: dedup and routing, both visible in what upstream got and in the ledger.
    let tuned = start_proxy(true, true);
    send(&tuned, &body);
    let s = seen.lock().unwrap().clone();
    let got: serde_json::Value = serde_json::from_slice(&s.body).unwrap();
    assert_eq!(got["model"], "claude-haiku-5-5");
    assert_eq!(got["messages"][2]["content"][0]["content"], big);
    assert!(got["messages"][4]["content"][0]["content"]
        .as_str()
        .unwrap()
        .starts_with("[rma proxy: same output as the earlier Read \"/r/src/lib.rs\" result"));
    wait_requests(2);
    let u = usage();
    let total = |f: fn(&UsageGain) -> u64| u.iter().map(f).sum::<u64>();
    assert_eq!(total(|x| x.routed), 1);
    assert_eq!(total(|x| x.dedup_blocks), 1);
    assert!(total(|x| x.dedup_saved_bytes) > 2000);

    // P6: subagent requests (x-claude-code-agent-id) get a lower effort; the main
    // agent's, and an effort already at or below the target, pass byte for byte.
    let effort_proxy = {
        let mut cfg = rma_core::Config::default();
        cfg.daemon.autostart = false;
        cfg.proxy.upstream = upstream.clone();
        cfg.proxy.subagent_effort = "low".into();
        cfg.proxy.subagent_model = "claude-haiku-5-5".into();
        rt.block_on(async {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap();
            tokio::spawn(rma_proxy::serve(l, cfg));
            format!("http://{addr}")
        })
    };
    let send_as = |agent: Option<&str>, body: &serde_json::Value| -> serde_json::Value {
        rt.block_on(async {
            let mut r = reqwest::Client::new()
                .post(format!("{effort_proxy}/v1/messages"))
                .header("x-api-key", "sk-test")
                .body(serde_json::to_vec(body).unwrap());
            if let Some(a) = agent {
                r = r.header("x-claude-code-agent-id", a);
            }
            assert_eq!(r.send().await.unwrap().status(), 200);
        });
        serde_json::from_slice(&seen.lock().unwrap().body).unwrap()
    };
    let mut medium = serde_json::json!({"model": "m", "stream": true, "max_tokens": 10,
        "messages": [{"role": "user", "content": "x"}], "output_config": {"effort": "medium"}});
    let got = send_as(Some("sub1"), &medium);
    assert_eq!(got["output_config"]["effort"], "low");
    assert_eq!(
        got["model"], "claude-haiku-5-5",
        "P5b: subagents routed from request one"
    );
    assert_eq!(send_as(None, &medium), medium, "main agent untouched");
    medium["output_config"]["effort"] = "low".into();
    medium["model"] = "claude-haiku-5-5".into();
    assert_eq!(
        send_as(Some("sub1"), &medium),
        medium,
        "already low and haiku: untouched"
    );
    wait_requests(5);
    assert!(
        usage().iter().any(|u| u.agent.as_deref() == Some("sub1")),
        "subagent usage attributed from the header"
    );

    let _ = client.call(Op::Shutdown);
}
