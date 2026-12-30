use rma_collab::bridge::Bridge;
use rma_collab::message::{Draft, Kind};
use rma_collab::Store;
use rma_core::config::{CollabMode, CollaborationConfig};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};

fn call(a: SocketAddr, method: &str, path: &str, head: &str, body: &str) -> (u16, String) {
    let mut s = TcpStream::connect(a).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\n{head}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let code = out[9..12].parse().unwrap();
    (code, out.split_once("\r\n\r\n").unwrap().1.to_string())
}

#[test]
fn outside_agents_over_http() {
    let d = tempfile::tempdir().unwrap();
    let s = Store::create(
        d.path(),
        "",
        CollabMode::Debate,
        vec!["claude".into()],
        None,
    )
    .unwrap();
    s.post(Draft::new(
        "user",
        vec!["claude".into()],
        Kind::UserMessage,
        "QUESTION",
    ))
    .unwrap();
    let b = Bridge {
        store: Store::open(d.path(), s.id()).unwrap(),
        cfg: CollaborationConfig::default(),
        run_here: vec!["claude".into()],
        token: "t0k".into(),
    };
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = l.local_addr().unwrap();
    std::thread::spawn(move || b.serve(l));

    let ok = "Host: 127.0.0.1:1\r\nAuthorization: Bearer t0k\r\n";
    assert_eq!(
        call(a, "GET", "/v1/messages", "Host: localhost\r\n", "").0,
        401
    );
    let wrong = "Host: localhost\r\nAuthorization: Bearer nope\r\n";
    assert_eq!(call(a, "GET", "/v1/messages", wrong, "").0, 401);
    let rebound = "Host: evil.example\r\nAuthorization: Bearer t0k\r\n";
    assert_eq!(call(a, "GET", "/v1/messages", rebound, "").0, 403);
    assert_eq!(call(a, "GET", "/nope", ok, "").0, 404);

    let (c, body) = call(a, "GET", "/v1/prompt?agent=gpt", ok, "");
    assert!(c == 200 && body.contains("QUESTION"), "{body}");

    let post = r#"{"sender":"gpt","content":"ANSWER","reply_to":"m0001"}"#;
    assert_eq!(call(a, "POST", "/v1/messages", ok, post).0, 201);
    assert_eq!(call(a, "POST", "/v1/messages", ok, post).0, 409);
    for sender in ["user", "claude", "rma"] {
        let p = format!(r#"{{"sender":"{sender}","content":"x"}}"#);
        assert_eq!(call(a, "POST", "/v1/messages", ok, &p).0, 400, "{sender}");
    }
    let (_, body) = call(a, "GET", "/v1/messages?after=m0001", ok, "");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_eq!(
        (&v[0]["sender"], &v[0]["origin"]),
        (&"gpt".into(), &"http bridge".into())
    );
    assert_eq!(s.messages().unwrap().len(), 2);
}
