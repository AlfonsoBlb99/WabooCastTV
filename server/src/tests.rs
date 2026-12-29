use super::*;
use std::fs;
use std::net::Ipv4Addr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .join("target")
            .join(format!("test_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test dir");
        Self(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn spawn_test_server(
    pin: &str,
    files: Vec<PathBuf>,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    spawn_test_server_with_encoder(pin, files, HwEncoder::Libx264).await
}

async fn spawn_test_server_with_encoder(
    pin: &str,
    files: Vec<PathBuf>,
    hw_encoder: HwEncoder,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let state = AppState {
        queue: QueueState::from_paths(&files)
            .await
            .expect("valid test files"),
        playback: PlaybackStateStore::new(),
        subtitles: SubtitleState::new(),
        series_prefs: series::SeriesPrefsStore::in_memory(),
        thumbnails: ThumbnailCache::with_default_budget(),
        auth: AuthState::new(pin.to_string()),
        hw_encoder: tokio::sync::watch::channel(Some(hw_encoder)).1,
        http_port: addr.port(),
    };
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            build_router(state).into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (addr, server)
}

async fn send_http_bytes(addr: SocketAddr, request: &[u8]) -> (String, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request).await.expect("write request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read response");
    let pos = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("valid HTTP response");
    let headers = String::from_utf8_lossy(&response[..pos]).into_owned();
    let body = response[pos + 4..].to_vec();
    (headers, body)
}

async fn send_http(addr: SocketAddr, request: &[u8]) -> (String, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request).await.expect("write request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("read response");
    let (headers, body) = response
        .split_once("\r\n\r\n")
        .expect("valid HTTP response");
    (headers.to_string(), body.to_string())
}

async fn send_http_headers_only(addr: SocketAddr, request: &[u8]) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request).await.expect("write request");
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await.expect("read chunk");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            return String::from_utf8_lossy(&buf[..pos]).into_owned();
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

async fn post_pair(addr: SocketAddr, pin: &str) -> (String, String) {
    let body = format!(r#"{{"pin":"{pin}"}}"#);
    let req = format!(
        "POST /api/pair HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    send_http(addr, req.as_bytes()).await
}

#[test]
fn cli_parses_defaults() {
    let cli = Cli::try_parse_from(["waboocast"]).expect("parse defaults");
    assert_eq!(cli.bind, IpAddr::V4(if cfg!(windows) { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST }));
    assert!(!cli.no_browser);
    let private = Cli::try_parse_from(["waboocast", "--bind", "127.0.0.1", "--no-browser"]).unwrap();
    assert!(private.no_browser && private.bind.is_loopback());
    assert_eq!(cli.port, 8080);
    assert!(cli.pin.is_none());
    assert!(cli.files.is_empty());
}

#[test]
fn cli_parses_bind_port_and_multiple_files() {
    let cli = Cli::try_parse_from([
        "waboocast",
        "-b",
        "192.168.1.42",
        "-p",
        "9090",
        "--pin",
        "123456",
        "video1.mp4",
        "video2.mkv",
    ])
    .expect("parse args");
    assert_eq!(cli.bind, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)));
    assert_eq!(cli.port, 9090);
    assert_eq!(cli.pin.as_deref(), Some("123456"));
    assert_eq!(
        cli.files,
        vec![PathBuf::from("video1.mp4"), PathBuf::from("video2.mkv")]
    );
}

#[test]
fn cli_validates_pin_format() {
    for valid in ["0000", "12345", "987654"] {
        let cli = Cli::try_parse_from(["waboocast", "--pin", valid]).expect("valid pin");
        assert_eq!(cli.pin.as_deref(), Some(valid));
    }
    for invalid in ["", "123", "1234567", "12a4", "12 4"] {
        assert!(
            Cli::try_parse_from(["waboocast", "--pin", invalid]).is_err(),
            "expected invalid pin '{invalid}' to fail"
        );
    }
}

#[test]
fn validate_files_accepts_regular_files_and_canonicalizes() {
    let dir = TestDir::new("validate_ok");
    let f1 = dir.0.join("a.mp4");
    let f2 = dir.0.join("b.mkv");
    fs::write(&f1, b"a").expect("write f1");
    fs::write(&f2, b"b").expect("write f2");

    let v1 = queue::validate_and_canonicalize(&f1).expect("validate f1");
    let v2 = queue::validate_and_canonicalize(&f2).expect("validate f2");
    assert_eq!(v1.path, fs::canonicalize(&f1).unwrap());
    assert_eq!(v2.path, fs::canonicalize(&f2).unwrap());
}

#[test]
fn validate_files_rejects_missing_file_and_directory() {
    let dir = TestDir::new("validate_err");
    let missing = dir.0.join("does_not_exist.mp4");

    let err_missing =
        queue::validate_and_canonicalize(&missing).expect_err("missing file should fail");
    assert!(err_missing.contains("cannot access"));

    let err_dir =
        queue::validate_and_canonicalize(&dir.0).expect_err("directory should fail");
    assert!(err_dir.contains("not a regular file"));
}

#[tokio::test]
async fn health_endpoint_returns_200_with_expected_json() {
    let dir = TestDir::new("health_ok");
    let f1 = dir.0.join("a.mp4");
    let f2 = dir.0.join("b.mkv");
    fs::write(&f1, b"video1").expect("write f1");
    fs::write(&f2, b"video2").expect("write f2");

    let (addr, server) = spawn_test_server("123456", vec![f1, f2]).await;

    let (headers, body) = send_http(
        addr,
        b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    server.abort();

    assert!(
        headers.starts_with("HTTP/1.1 200 OK"),
        "unexpected status line: {headers}"
    );

    let json: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");
    assert_eq!(json["status"], "ok");
    assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(json["files_loaded"], 2);
    assert_eq!(json["hw_encoder"], "libx264");
}

#[tokio::test]
async fn pair_endpoint_issues_token_and_locks_out_after_failed_attempts() {
    let (addr, server) = spawn_test_server("482910", vec![]).await;

    // Valid PIN returns 200 with a 64-char hex token.
    let (headers, body) = post_pair(addr, "482910").await;
    assert!(headers.starts_with("HTTP/1.1 200 OK"), "{headers}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");
    let token = json["token"].as_str().expect("token string");
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));

    // 5 consecutive wrong PINs return 401 and trigger lockout.
    for _ in 0..auth::MAX_FAILED_PIN_ATTEMPTS {
        let (h, _) = post_pair(addr, "000000").await;
        assert!(h.starts_with("HTTP/1.1 401 Unauthorized"), "{h}");
    }

    // Subsequent attempt returns 429 even with the correct PIN while locked.
    let (locked_headers, _) = post_pair(addr, "482910").await;
    assert!(
        locked_headers.starts_with("HTTP/1.1 429 Too Many Requests"),
        "{locked_headers}"
    );

    server.abort();
}

#[tokio::test]
async fn protected_http_route_requires_valid_bearer_token() {
    let (addr, server) = spawn_test_server("135790", vec![]).await;

    let (_, pair_body) = post_pair(addr, "135790").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Missing token -> 401.
    let (h, _) = send_http(
        addr,
        b"GET /api/auth/verify HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 401 Unauthorized"), "{h}");

    // Invalid token -> 401.
    let (h, _) = send_http(
        addr,
        b"GET /api/auth/verify HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer deadbeef\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 401 Unauthorized"), "{h}");

    // Query param token is NOT accepted on non-WS HTTP routes -> 401.
    let query_req = format!(
        "GET /api/auth/verify?token={token} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    );
    let (h, _) = send_http(addr, query_req.as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 401 Unauthorized"), "{h}");

    // Valid Bearer token -> 200.
    let ok_req = format!(
        "GET /api/auth/verify HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (h, body) = send_http(addr, ok_req.as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");
    assert_eq!(json["authenticated"], true);

    server.abort();
}

#[tokio::test]
async fn websocket_route_requires_valid_token_via_header_or_query() {
    let (addr, server) = spawn_test_server("246810", vec![]).await;

    let (_, pair_body) = post_pair(addr, "246810").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let ws_base = |path: &str, auth: Option<&str>| -> String {
        let auth_line = match auth {
            Some(v) => format!("Authorization: Bearer {v}\r\n"),
            None => String::new(),
        };
        format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\n{auth_line}Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
    };

    // Missing token -> 401 before upgrade.
    let h = send_http_headers_only(addr, ws_base("/ws", None).as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 401 Unauthorized"), "{h}");

    // Invalid token -> 401 before upgrade.
    let h = send_http_headers_only(addr, ws_base("/ws", Some("badtoken")).as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 401 Unauthorized"), "{h}");

    // Valid Bearer header -> 101 Switching Protocols.
    let h = send_http_headers_only(addr, ws_base("/ws", Some(&token)).as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 101 Switching Protocols"), "{h}");

    let bearer_url = format!("/ws?token={token}");
    let h = send_http_headers_only(addr, ws_base(&bearer_url, None).as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 401"));
    let (_, token) = authed_http(addr, "POST", "/api/auth/ticket/ws", &token, None).await;
    let query_path = format!("/ws?token={token}");
    let h = send_http_headers_only(addr, ws_base(&query_path, None).as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 101 Switching Protocols"), "{h}");

    let h = send_http_headers_only(addr, ws_base(&query_path, None).as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 401"));
    server.abort();
}

#[tokio::test]
async fn subtitle_upload_enforces_auth_and_size_limit() {
    let (addr, server) = spawn_test_server("998877", vec![]).await;

    let (_, pair_body) = post_pair(addr, "998877").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Unauthenticated -> 401.
    let unauth = "POST /api/subtitles HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntest";
    let (h, _) = send_http(addr, unauth.as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 401 Unauthorized"), "{h}");

    // Authenticated small valid .srt payload -> 200 with id, format, bytes.
    let small = b"1\n00:00:00,000 --> 00:00:01,000\nHello\n";
    let small_req = format!(
        "POST /api/subtitles HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        small.len()
    );
    let mut raw = small_req.into_bytes();
    raw.extend_from_slice(small);
    let (h, body) = send_http(addr, &raw).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");
    assert!(queue::is_valid_uuid(json["id"].as_str().unwrap_or("")));
    assert_eq!(json["format"], "srt");
    assert_eq!(json["bytes"], small.len());

    // Authenticated valid .srt payload between 2 MiB (axum default) and 5 MiB -> 200.
    let mid_len = 3 * 1024 * 1024;
    let mid_header = format!(
        "POST /api/subtitles HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Length: {mid_len}\r\nConnection: close\r\n\r\n"
    );
    let srt_prefix = b"1\n00:00:00,000 --> 00:00:01,000\n";
    let mut mid_raw = Vec::with_capacity(mid_header.len() + mid_len);
    mid_raw.extend_from_slice(mid_header.as_bytes());
    mid_raw.extend_from_slice(srt_prefix);
    mid_raw.resize(mid_header.len() + mid_len, b'x');
    let (h, body) = send_http(addr, &mid_raw).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "3 MiB failed: {h}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");
    assert_eq!(json["format"], "srt");
    assert_eq!(json["bytes"], mid_len);

    // Authenticated payload exceeding MAX_SUBTITLE_UPLOAD_BYTES -> 413 Payload Too Large.
    let oversized_len = MAX_SUBTITLE_UPLOAD_BYTES + 1;
    let header = format!(
        "POST /api/subtitles HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Length: {oversized_len}\r\nConnection: close\r\n\r\n"
    );
    let stream = TcpStream::connect(addr).await.expect("connect");
    let (mut reader, mut writer) = stream.into_split();
    let write_task = tokio::spawn(async move {
        if writer.write_all(header.as_bytes()).await.is_err() {
            return writer;
        }
        let chunk = vec![b'a'; 64 * 1024];
        let mut remaining = oversized_len;
        while remaining > 0 {
            let to_write = remaining.min(chunk.len());
            if writer.write_all(&chunk[..to_write]).await.is_err() {
                break;
            }
            remaining -= to_write;
        }
        writer
    });
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
        }
    }
    let _ = write_task.await;
    let response = String::from_utf8_lossy(&buf);
    assert!(
        response.starts_with("HTTP/1.1 413 Payload Too Large"),
        "expected 413, got: {}",
        response.lines().next().unwrap_or("")
    );

    server.abort();
}

async fn authed_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    json_body: Option<&str>,
) -> (String, String) {
    let req = match json_body {
        Some(body) => format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
        None => format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        ),
    };
    send_http(addr, req.as_bytes()).await
}

struct WsTestClient {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl WsTestClient {
    async fn connect(addr: SocketAddr, token: &str) -> Self {
        Self::connect_with(addr, token, "").await
    }

    async fn connect_with(addr: SocketAddr, token: &str, extra_headers: &str) -> Self {
        let mut stream = TcpStream::connect(addr).await.expect("connect ws");
        let (token, query) = token.split_once('&').unwrap_or((token, ""));
        let req = format!(
            "GET /ws?{query} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\n{extra_headers}Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.expect("write ws upgrade");

        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        let header_end = loop {
            let n = stream.read(&mut chunk).await.expect("read ws headers");
            assert!(n > 0, "unexpected EOF during WS handshake");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
        };
        let headers = String::from_utf8_lossy(&buf[..header_end]);
        assert!(headers.starts_with("HTTP/1.1 101 Switching Protocols"), "{headers}");
        let remaining = buf.split_off(header_end + 4);
        Self {
            stream,
            buf: remaining,
        }
    }

    async fn read_exact_buffered(&mut self, len: usize) -> Vec<u8> {
        let mut tmp = [0u8; 1024];
        while self.buf.len() < len {
            let n = self.stream.read(&mut tmp).await.expect("read ws frame");
            assert!(n > 0, "unexpected EOF reading WS frame");
            self.buf.extend_from_slice(&tmp[..n]);
        }
        let rest = self.buf.split_off(len);
        std::mem::replace(&mut self.buf, rest)
    }

    async fn read_text_json(&mut self) -> serde_json::Value {
        let hdr = self.read_exact_buffered(2).await;
        assert_eq!(hdr[0] & 0x0f, 0x01, "expected text frame");
        let len_flag = (hdr[1] & 0x7f) as usize;
        let payload_len = match len_flag {
            126 => {
                let ext = self.read_exact_buffered(2).await;
                u16::from_be_bytes([ext[0], ext[1]]) as usize
            }
            127 => {
                let ext = self.read_exact_buffered(8).await;
                u64::from_be_bytes(ext.try_into().unwrap()) as usize
            }
            n => n,
        };
        let payload = self.read_exact_buffered(payload_len).await;
        serde_json::from_slice(&payload).expect("valid JSON WS frame")
    }

    async fn send_text(&mut self, text: &str) {
        let bytes = text.as_bytes();
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut frame = Vec::with_capacity(bytes.len() + 14);
        frame.push(0x81); // FIN + text opcode
        if bytes.len() < 126 {
            frame.push(0x80 | (bytes.len() as u8));
        } else {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, &b) in bytes.iter().enumerate() {
            frame.push(b ^ mask[i % 4]);
        }
        self.stream.write_all(&frame).await.expect("write ws frame");
    }
}

#[tokio::test]
async fn queue_endpoints_manage_multi_format_items_without_leaking_paths() {
    let dir = TestDir::new("queue_ops");
    let f_mp4 = dir.0.join("movie.mp4");
    let f_mkv = dir.0.join("episode.MKV");
    let f_avi = dir.0.join("clip.avi");
    let f_mp3 = dir.0.join("song.mp3");
    fs::write(&f_mp4, b"mp4data").expect("write mp4");
    fs::write(&f_mkv, b"mkvdata123").expect("write mkv");
    fs::write(&f_avi, b"avidata").expect("write avi");
    fs::write(&f_mp3, b"mp3data").expect("write mp3");

    let (addr, server) = spawn_test_server("112233", vec![f_mp4.clone()]).await;
    let (_, pair_body) = post_pair(addr, "112233").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Add multiple formats via POST /api/queue.
    let add_body = serde_json::json!({
        "paths": [f_mkv, f_avi, f_mp3]
    })
    .to_string();
    let (h, body) = authed_http(addr, "POST", "/api/queue", &token, Some(&add_body)).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    // Raw directory path must never appear in the public JSON snapshot.
    assert!(
        !body.contains(&dir.0.to_string_lossy().to_string()),
        "raw path leaked in snapshot: {body}"
    );

    let snap: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");
    let items = snap["items"].as_array().expect("items array");
    assert_eq!(items.len(), 4);
    assert_eq!(items[0]["name"], "movie.mp4");
    assert_eq!(items[0]["extension"], "mp4");
    assert_eq!(items[1]["extension"], "mkv");
    assert_eq!(items[2]["extension"], "avi");
    assert_eq!(items[3]["extension"], "mp3");
    assert_eq!(items[1]["size_bytes"], 10);

    let ids: Vec<String> = items
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect();
    for id in &ids {
        assert!(queue::is_valid_uuid(id), "expected UUID v4, got {id}");
    }
    assert_eq!(snap["current_id"], ids[0]);

    // /health reflects updated queue length.
    let (_, health_body) = send_http(
        addr,
        b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    let health_json: serde_json::Value = serde_json::from_str(&health_body).unwrap();
    assert_eq!(health_json["files_loaded"], 4);

    // Reorder with invalid permutation -> 400 and preserves order.
    let bad_reorder = serde_json::json!({ "ids": [ids[0], ids[1]] }).to_string();
    let (h, _) =
        authed_http(addr, "PUT", "/api/queue/reorder", &token, Some(&bad_reorder)).await;
    assert!(h.starts_with("HTTP/1.1 400 Bad Request"), "{h}");

    // Reorder with valid permutation -> 200.
    let new_order = vec![ids[2].clone(), ids[0].clone(), ids[3].clone(), ids[1].clone()];
    let good_reorder = serde_json::json!({ "ids": new_order }).to_string();
    let (h, body) = authed_http(
        addr,
        "PUT",
        "/api/queue/reorder",
        &token,
        Some(&good_reorder),
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let snap: serde_json::Value = serde_json::from_str(&body).unwrap();
    let actual_ids: Vec<String> = snap["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(actual_ids, new_order);
    assert_eq!(snap["current_id"], ids[0]);

    // Select, next, prev, and moving past last item sets current_id to null.
    let (h, body) = authed_http(
        addr,
        "POST",
        &format!("/api/queue/select/{}", ids[3]),
        &token,
        None,
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["current_id"],
        ids[3]
    );

    let (_, body) = authed_http(addr, "POST", "/api/queue/next", &token, None).await;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["current_id"],
        ids[1]
    );

    let (_, body) = authed_http(addr, "POST", "/api/queue/next", &token, None).await;
    assert!(serde_json::from_str::<serde_json::Value>(&body).unwrap()["current_id"].is_null());

    let (_, body) = authed_http(addr, "POST", "/api/queue/prev", &token, None).await;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["current_id"],
        ids[1]
    );

    // Removing the active item selects the previous item (since it was last).
    let (h, body) = authed_http(
        addr,
        "DELETE",
        &format!("/api/queue/{}", ids[1]),
        &token,
        None,
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let snap: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(snap["items"].as_array().unwrap().len(), 3);
    assert_eq!(snap["current_id"], ids[3]);

    // Removing unknown UUID -> 404.
    let (h, _) = authed_http(
        addr,
        "DELETE",
        "/api/queue/00000000-0000-4000-8000-000000000000",
        &token,
        None,
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 404 Not Found"), "{h}");

    for method in ["DELETE", "GET", "DELETE"] {
        let (h, body) = authed_http(addr, method, "/api/queue", &token, None).await;
        assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
        let snap: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(snap["items"], serde_json::json!([]));
        assert!(snap["current_id"].is_null());
        assert!(snap["revision"].as_u64().unwrap_or(0) > 0);
    }
    assert_eq!(fs::read(&f_mp4).unwrap(), b"mp4data");

    server.abort();
}

#[tokio::test]
async fn queue_and_media_endpoints_block_path_traversal_and_serve_registered_uuids() {
    let dir = TestDir::new("media_sec");
    let sub = dir.0.join("nested");
    fs::create_dir_all(&sub).expect("create subdir");
    let f_mp4 = dir.0.join("sample.mp4");
    fs::write(&f_mp4, b"FAKE-MP4-BYTES").expect("write mp4");

    let (addr, server) = spawn_test_server("445566", vec![f_mp4.clone()]).await;
    let (_, pair_body) = post_pair(addr, "445566").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // POST /api/queue rejects traversal (..), missing files, and directories.
    let traversal_path = sub.join("..").join("sample.mp4");
    for bad_path in [traversal_path, dir.0.join("missing.mp4"), dir.0.clone()] {
        let body = serde_json::json!({ "paths": [bad_path] }).to_string();
        let (h, _) = authed_http(addr, "POST", "/api/queue", &token, Some(&body)).await;
        assert!(
            h.starts_with("HTTP/1.1 400 Bad Request"),
            "expected 400, got: {h}"
        );
    }

    // Fetch registered UUID and stream it via GET /api/media/{id}.
    let (_, q_body) = authed_http(addr, "GET", "/api/queue", &token, None).await;
    let id = serde_json::from_str::<serde_json::Value>(&q_body).unwrap()["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (h, body) =
        authed_http(addr, "GET", &format!("/api/media/{id}"), &token, None).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    assert!(
        h.to_ascii_lowercase().contains("content-type: video/mp4"),
        "missing Content-Type in {h}"
    );
    assert_eq!(body, "FAKE-MP4-BYTES");

    let (_, ticket) = authed_http(addr, "POST", &format!("/api/auth/ticket/{id}"), &token, None).await;
    for (path, status) in [
        (format!("/api/media/{id}?token={ticket}"), "200"),
        (format!("/api/media/{id}?token={token}"), "401"),
        (format!("/api/queue?token={ticket}"), "401"),
        (format!("/api/media/{id}?token=invalid"), "401"),
        (format!("/api/media/{id}/thumbnail?token={token}"), "401"),
        (format!("/api/queue?token={token}"), "401"),
    ] {
        let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        let (headers, _) = send_http(addr, request.as_bytes()).await;
        assert!(headers.starts_with(&format!("HTTP/1.1 {status}")), "{headers}");
    }

    // Unknown UUID, traversal attempts, and raw paths all return 404.
    for bad_media_path in [
        "/api/media/00000000-0000-4000-8000-000000000000",
        "/api/media/..%2FREADME.md",
        "/api/media/..%5CREADME.md",
        "/api/media/..",
        "/api/media/sample.mp4",
    ] {
        let (h, _) = authed_http(addr, "GET", bad_media_path, &token, None).await;
        assert!(
            h.starts_with("HTTP/1.1 404 Not Found"),
            "expected 404 for {bad_media_path}, got: {h}"
        );
    }

    server.abort();
}

#[tokio::test]
async fn manual_audio_during_probe_supersedes_the_previous_choice() {
    let dir = TestDir::new("audio_probe");
    let file = dir.0.join("Dark.S01E02.mp4");
    fs::write(&file, b"probe").unwrap();
    let state = AppState {
        queue: QueueState::new(),
        playback: PlaybackStateStore::new(),
        subtitles: SubtitleState::new(),
        series_prefs: series::SeriesPrefsStore::in_memory(),
        thumbnails: ThumbnailCache::with_default_budget(),
        auth: AuthState::new("314159".to_string()),
        hw_encoder: tokio::sync::watch::channel(Some(HwEncoder::Libx264)).1,
        http_port: 8080,
    };
    let (_, mut pending, _) = state.queue.enqueue_files_fast(&[file]).await.unwrap();
    let (id, _, key) = pending.pop().unwrap();
    record_audio_preference(&state, 1);
    apply_series_preferences(&state, &id).await;
    assert_eq!(state.playback.snapshot().audio_track, 1);
    record_audio_preference(&state, 0);
    let info = media::MediaInfo {
        audio_tracks: (0..2).map(|index| media::AudioTrack {
            index, codec: "aac".into(), language: None, title: None, channels: Some(2),
        }).collect(),
        duration_ms: None, format_name: None, video_codec: None, video_profile: None,
        video_pix_fmt: None, color_transfer: None, width: None, height: None, subtitle_tracks: vec![],
        chapters: vec![], direct_play: true,
    };
    assert!(state.queue.update_probed_item(&id, key, Some(info), false));
    apply_series_preferences(&state, &id).await;
    assert_eq!(state.playback.snapshot().audio_track, 0);
}

#[tokio::test]
async fn automatic_ass_choice_is_inspected_again_per_episode_and_manual_is_kept() {
    let dir = TestDir::new("ass_series");
    let files = ["Dark.S01E01.mp4", "Dark.S01E02.mp4"].map(|name| dir.0.join(name));
    let scripts = ["Simple", "{\\pos(1,1)}Cartel"].map(|text| {
        format!("[Script Info]\n[Events]\nDialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{text}\n")
    });
    for (file, script) in files.iter().zip(&scripts) {
        fs::write(file, b"unprobed").unwrap();
        fs::write(file.with_extension("ass"), script).unwrap();
    }
    let state = AppState {
        queue: QueueState::from_paths(&files).await.unwrap(),
        playback: PlaybackStateStore::new(),
        subtitles: SubtitleState::new(),
        series_prefs: series::SeriesPrefsStore::in_memory(),
        thumbnails: ThumbnailCache::with_default_budget(),
        auth: AuthState::new("314159".to_string()),
        hw_encoder: tokio::sync::watch::channel(Some(HwEncoder::Libx264)).1,
        http_port: 8080,
    };
    auto_scan_subtitles_for_items(&state).await;
    let first = state.queue.current_id().unwrap();
    let simple = state.subtitles.list_external(Some(&first))[0].id.clone();

    for (auto, next_burn_in) in [(true, true), (false, false)] {
        state.queue.select_removing_prev(&first, None).unwrap();
        let chosen = SubtitleSelection {
            enabled: true,
            source: Some(SubtitleSource::External { id: simple.clone() }),
            auto,
            ..Default::default()
        };
        let response = set_subtitle_state(State(state.clone()), Json(chosen)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!state.subtitles.selection().burn_in);

        let next = state.queue.snapshot().items[1].id.clone();
        state.queue.select_removing_prev(&next, None).unwrap();
        apply_series_preferences(&state, &next).await;
        let selection = state.subtitles.selection();
        assert_ne!(selection.source, Some(SubtitleSource::External { id: simple.clone() }));
        assert_eq!(selection.burn_in, next_burn_in, "auto={auto}");
    }
}

#[tokio::test]
async fn audio_follows_the_series_from_local_and_remote_selections() {
    let dir = TestDir::new("audio_series");
    let files = ["Dark S01E01.mp4", "Dark S01E02.mp4", "Other S01E01.mp4"]
        .map(|name| dir.0.join(name));
    for file in &files {
        fs::write(file, b"unprobed").unwrap();
    }
    let (addr, server) = spawn_test_server("778899", files.to_vec()).await;
    let (_, body) = post_pair(addr, "778899").await;
    let pair: serde_json::Value = serde_json::from_str(&body).unwrap();
    let token = pair["token"].as_str().unwrap();
    let mut web = WsTestClient::connect(addr, token).await;
    let first = web.read_text_json().await["queue"]["current_id"].clone();
    web.read_text_json().await;
    web.read_text_json().await;
    web.send_text(r#"{"type":"set_audio_track","track_index":1}"#).await;
    assert_eq!(web.read_text_json().await["playback"]["audio_track"], 1);
    web.send_text(r#"{"type":"next"}"#).await;
    let next = web.read_text_json().await;
    assert_ne!(next["queue"]["current_id"], first);
    assert_eq!(next["queue"]["audio_track"], 1);

    let mut tv = WsTestClient::connect(addr, &format!("{token}&role=player")).await;
    assert_eq!(tv.read_text_json().await["queue"]["audio_track"], 1);
    tv.read_text_json().await;
    tv.read_text_json().await;
    tv.send_text(r#"{"type":"set_audio_track","track_index":2}"#).await;
    tv.send_text(r#"{"type":"prev"}"#).await;
    let prev = tv.read_text_json().await;
    assert_eq!(prev["queue"]["current_id"], first);
    assert_eq!(prev["queue"]["audio_track"], 2);
    tv.send_text(r#"{"type":"set_audio_track","track_index":0}"#).await;
    tv.send_text(r#"{"type":"next"}"#).await;
    assert_eq!(tv.read_text_json().await["queue"]["audio_track"], 0);
    tv.send_text(r#"{"type":"set_audio_track","track_index":1}"#).await;
    tv.send_text(r#"{"type":"next"}"#).await;
    assert_eq!(tv.read_text_json().await["queue"]["audio_track"], 0);
    server.abort();
}

#[tokio::test]
async fn websocket_syncs_initial_state_broadcasts_http_updates_and_auto_advances_on_ended() {
    let dir = TestDir::new("ws_sync");
    let f1 = dir.0.join("first.mp4");
    let f2 = dir.0.join("second.mkv");
    fs::write(&f1, b"one").expect("write f1");
    fs::write(&f2, b"two").expect("write f2");

    let (addr, server) = spawn_test_server("778899", vec![f1.clone()]).await;
    let (_, pair_body) = post_pair(addr, "778899").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let mut ws = WsTestClient::connect(addr, &token).await;

    // 1. Initial queue_state and subtitle_state snapshots on connect.
    let init = ws.read_text_json().await;
    assert_eq!(init["type"], "queue_state");
    assert_eq!(init["queue"]["items"].as_array().unwrap().len(), 1);
    let id1 = init["queue"]["items"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(init["queue"]["current_id"], id1);

    let init_sub = ws.read_text_json().await;
    assert_eq!(init_sub["type"], "subtitle_state");
    assert_eq!(init_sub["subtitle"]["enabled"], false);

    let init_pb = ws.read_text_json().await;
    assert_eq!(init_pb["type"], "playback_state");
    assert_eq!(init_pb["playback"]["playing"], false);
    assert_eq!(init_pb["playback"]["speed"], 1.0);
    assert_eq!(init_pb["playback"]["volume"], 100);

    // 2. Adding a file via HTTP broadcasts updated queue_state over WS.
    let add_body = serde_json::json!({ "paths": [f2] }).to_string();
    let (h, _) = authed_http(addr, "POST", "/api/queue", &token, Some(&add_body)).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");

    let added = ws.read_text_json().await;
    assert_eq!(added["type"], "queue_state");
    assert_eq!(added["queue"]["items"].as_array().unwrap().len(), 2);
    let id2 = added["queue"]["items"][1]["id"].as_str().unwrap().to_string();
    assert_eq!(added["queue"]["current_id"], id1);

    // 3. Malformed message returns {"type":"error",...} without closing the socket.
    ws.send_text("not-json").await;
    let err_msg = ws.read_text_json().await;
    assert_eq!(err_msg["type"], "error");

    // 4. Sending {"type":"ended","id": id1} auto-advances current_id to id2.
    ws.send_text(&serde_json::json!({ "type": "ended", "id": id1 }).to_string())
        .await;
    let advanced = ws.read_text_json().await;
    assert_eq!(advanced["type"], "queue_state");
    assert_eq!(advanced["queue"]["current_id"], id2);

    // 5. Sending {"type":"ended","id": id2} at end of queue sets current_id to null.
    ws.send_text(&serde_json::json!({ "type": "ended", "id": id2 }).to_string())
        .await;
    let finished = ws.read_text_json().await;
    assert_eq!(finished["type"], "queue_state");
    assert!(finished["queue"]["current_id"].is_null());

    server.abort();
}

#[tokio::test]
async fn auto_removes_episode_watched_at_95_percent_on_next_and_select() {
    let dir = TestDir::new("watched_95");
    let ep1 = dir.0.join("ep01.mp4");
    let ep2 = dir.0.join("ep02.mp4");
    let ep3 = dir.0.join("ep03.mp4");
    for f in [&ep1, &ep2, &ep3] {
        fs::write(f, b"fake").unwrap();
    }

    let (addr, server) = spawn_test_server("555999", vec![ep1, ep2, ep3]).await;
    let (_, pair_body) = post_pair(addr, "555999").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, q_body) = authed_http(addr, "GET", "/api/queue", &token, None).await;
    let q_json: serde_json::Value = serde_json::from_str(&q_body).unwrap();
    let id1 = q_json["items"][0]["id"].as_str().unwrap().to_string();
    let id2 = q_json["items"][1]["id"].as_str().unwrap().to_string();
    let id3 = q_json["items"][2]["id"].as_str().unwrap().to_string();

    let mut player_ws = WsTestClient::connect(addr, &format!("{token}&role=player&queue=current")).await;
    let initial = player_ws.read_text_json().await;
    assert_eq!(initial["queue"]["items"], serde_json::json!([q_json["items"][0]]));
    for _ in 0..2 {
        let _ = player_ws.read_text_json().await;
    }

    // 94% watched -> moving to next keeps ep1 in queue.
    player_ws
        .send_text(
            &serde_json::json!({
                "type": "playback_report",
                "playing": true,
                "buffering": false,
                "position_ms": 94_000,
                "duration_ms": 100_000,
                "speed": 1.0,
                "volume": 100,
                "current_id": id1
            })
            .to_string(),
        )
        .await;
    let _ = player_ws.read_text_json().await;

    let (h, body) = authed_http(addr, "POST", "/api/queue/next", &token, None).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let snap: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(snap["current_id"], id2);
    assert_eq!(snap["items"].as_array().unwrap().len(), 3);
    let advanced = player_ws.read_text_json().await;
    assert_eq!(advanced["queue"]["items"], serde_json::json!([snap["items"][1]]));

    // 95% watched on ep2 -> moving to next removes ep2 and advances to ep3.
    player_ws
        .send_text(
            &serde_json::json!({
                "type": "playback_report",
                "playing": true,
                "buffering": false,
                "position_ms": 95_000,
                "duration_ms": 100_000,
                "speed": 1.0,
                "volume": 100,
                "current_id": id2
            })
            .to_string(),
        )
        .await;
    let _ = player_ws.read_text_json().await;

    let (h, body) = authed_http(addr, "POST", "/api/queue/next", &token, None).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let snap: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(snap["current_id"], id3);
    let ids: Vec<&str> = snap["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![id1.as_str(), id3.as_str()]);

    // 97% watched on ep3 -> selecting ep1 removes ep3.
    player_ws
        .send_text(
            &serde_json::json!({
                "type": "playback_report",
                "playing": true,
                "buffering": false,
                "position_ms": 97_000,
                "duration_ms": 100_000,
                "speed": 1.0,
                "volume": 100,
                "current_id": id3
            })
            .to_string(),
        )
        .await;
    let _ = player_ws.read_text_json().await;

    let (h, body) = authed_http(
        addr,
        "POST",
        &format!("/api/queue/select/{id1}"),
        &token,
        None,
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let snap: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(snap["current_id"], id1);
    assert_eq!(snap["items"].as_array().unwrap().len(), 1);

    server.abort();
}

#[tokio::test]
async fn media_endpoint_supports_head_and_http_byte_ranges() {
    let dir = TestDir::new("media_range");
    let f_mp4 = dir.0.join("clip.mp4");
    let payload = b"0123456789ABCDEF";
    fs::write(&f_mp4, payload).expect("write mp4");

    let (addr, server) = spawn_test_server("556677", vec![f_mp4]).await;
    let (_, pair_body) = post_pair(addr, "556677").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, q_body) = authed_http(addr, "GET", "/api/queue", &token, None).await;
    let id = serde_json::from_str::<serde_json::Value>(&q_body).unwrap()["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/api/media/{id}");

    // Unauthenticated GET and HEAD -> 401.
    for method in ["GET", "HEAD"] {
        let req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        let (h, _) = send_http(addr, req.as_bytes()).await;
        assert!(h.starts_with("HTTP/1.1 401 Unauthorized"), "{method}: {h}");
    }

    // HEAD /api/media/{id} -> 200 OK, Accept-Ranges: bytes, Content-Length: 16, empty body.
    let (h, body) = authed_http(addr, "HEAD", &path, &token, None).await;
    let h_low = h.to_ascii_lowercase();
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    assert!(h_low.contains("accept-ranges: bytes"), "{h}");
    assert!(h_low.contains("content-type: video/mp4"), "{h}");
    assert!(h_low.contains("content-length: 16"), "{h}");
    assert!(body.is_empty(), "HEAD body must be empty, got: {body}");

    // GET without Range -> 200 OK, Accept-Ranges: bytes, full bytes.
    let (h, body) = authed_http(addr, "GET", &path, &token, None).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    assert!(h.to_ascii_lowercase().contains("accept-ranges: bytes"), "{h}");
    assert_eq!(body.as_bytes(), payload);

    // GET with valid byte ranges -> 206 Partial Content with exact headers and slice.
    for (range, expected_cr, expected_len, expected_body) in [
        ("bytes=0-3", "content-range: bytes 0-3/16", "content-length: 4", "0123"),
        ("bytes=4-7", "content-range: bytes 4-7/16", "content-length: 4", "4567"),
        ("bytes=-4", "content-range: bytes 12-15/16", "content-length: 4", "CDEF"),
    ] {
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nRange: {range}\r\nConnection: close\r\n\r\n"
        );
        let (h, body) = send_http(addr, req.as_bytes()).await;
        let h_low = h.to_ascii_lowercase();
        assert!(h.starts_with("HTTP/1.1 206 Partial Content"), "{range}: {h}");
        assert!(h_low.contains("accept-ranges: bytes"), "{range}: {h}");
        assert!(h_low.contains(expected_cr), "{range}: {h}");
        assert!(h_low.contains(expected_len), "{range}: {h}");
        assert_eq!(body, expected_body, "{range}");
    }

    // GET with unsatisfiable range -> 416 Range Not Satisfiable + Content-Range: bytes */16.
    let req_416 = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nRange: bytes=9999-\r\nConnection: close\r\n\r\n"
    );
    let (h, body) = send_http(addr, req_416.as_bytes()).await;
    let h_low = h.to_ascii_lowercase();
    assert!(h.starts_with("HTTP/1.1 416 Range Not Satisfiable"), "{h}");
    assert!(h_low.contains("content-range: bytes */16"), "{h}");
    assert!(body.is_empty());

    server.abort();
}

#[tokio::test]
async fn real_ffprobe_populates_media_metadata_when_installed() {
    let dir = TestDir::new("ffprobe_real");
    let sample_mp4 = dir.0.join("real_sample.mp4");

    // Generate a tiny 1-second H.264/AAC MP4 if ffmpeg is installed; otherwise skip cleanly.
    let generated = tokio::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=160x90:d=1",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=stereo",
            "-t",
            "1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-movflags",
            "+faststart",
        ])
        .arg(&sample_mp4)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;

    let Ok(status) = generated else {
        return;
    };
    if !status.success() {
        return;
    }

    let Some(info) = media::probe_file(&sample_mp4).await else {
        // ffprobe not installed even though ffmpeg ran; skip cleanly.
        return;
    };

    assert!(info.direct_play, "expected H.264/AAC MP4 to be direct_play: {info:?}");
    assert_eq!(info.video_codec.as_deref(), Some("h264"));
    assert_eq!(info.width, Some(160));
    assert_eq!(info.height, Some(90));
    assert!(info.duration_ms.unwrap_or(0) >= 900);
    assert_eq!(info.audio_tracks.len(), 1);
    assert_eq!(info.audio_tracks[0].codec, "aac");
}

#[tokio::test]
async fn real_ffmpeg_ram_pipe_transcodes_avi_and_remuxes_without_temp_files() {
    let dir = TestDir::new("ffmpeg_pipe");
    let sample_avi = dir.0.join("legacy.avi");
    let sample_mp4 = dir.0.join("compat.mp4");

    // Generate a tiny synthetic AVI (mpeg4 + mp3) and compatible MP4 (h264 + aac).
    let avi_ok = tokio::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=256x144:d=0.5",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=stereo",
            "-t",
            "0.5",
            "-c:v",
            "mpeg4",
            "-c:a",
            "libmp3lame",
        ])
        .arg(&sample_avi)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;

    let Ok(status) = avi_ok else {
        return;
    };
    if !status.success() {
        return;
    }

    let mp4_ok = tokio::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=green:s=256x144:d=0.5",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=stereo",
            "-t",
            "0.5",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-movflags",
            "+faststart",
        ])
        .arg(&sample_mp4)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;
    if !matches!(mp4_ok, Ok(s) if s.success()) {
        return;
    }

    let detected = transcode::detect_hw_encoder().await;
    let files_before = fs::read_dir(&dir.0).expect("read dir").count();
    assert_eq!(files_before, 2);

    let (addr, server) =
        spawn_test_server_with_encoder("314159", vec![sample_avi, sample_mp4], detected).await;
    let (_, pair_body) = post_pair(addr, "314159").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, q_body) = authed_http(addr, "GET", "/api/queue", &token, None).await;
    let items = serde_json::from_str::<serde_json::Value>(&q_body).unwrap()["items"]
        .as_array()
        .unwrap()
        .clone();
    let avi_id = items[0]["id"].as_str().unwrap().to_string();
    let mp4_id = items[1]["id"].as_str().unwrap().to_string();

    // Invalid query params -> 400 Bad Request.
    let (h, _) = authed_http(
        addr,
        "GET",
        &format!("/api/media/{avi_id}?mode=invalid"),
        &token,
        None,
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 400 Bad Request"), "{h}");

    // HEAD on AVI -> 200 OK, video/mp4, transcode mode, empty body.
    let (h, body) =
        authed_http(addr, "HEAD", &format!("/api/media/{avi_id}"), &token, None).await;
    let h_low = h.to_ascii_lowercase();
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    assert!(h_low.contains("content-type: video/mp4"), "{h}");
    assert!(h_low.contains("x-waboocast-stream-mode: transcode"), "{h}");
    assert!(body.is_empty());

    // GET on AVI (auto -> transcode over RAM pipe) -> valid fragmented MP4.
    let req_avi = format!(
        "GET /api/media/{avi_id} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (h, body) = send_http_bytes(addr, req_avi.as_bytes()).await;
    let h_low = h.to_ascii_lowercase();
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    assert!(h_low.contains("content-type: video/mp4"), "{h}");
    assert!(h_low.contains("x-waboocast-stream-mode: transcode"), "{h}");
    assert!(
        h_low.contains(&format!("x-waboocast-encoder: {}", detected.as_str())),
        "{h}"
    );
    assert!(
        body.windows(4).any(|w| w == b"ftyp") && body.windows(4).any(|w| w == b"moov"),
        "expected fragmented MP4 atoms in transcoded stream ({} bytes)",
        body.len()
    );

    // GET on compatible MP4 with ?mode=remux -> valid fragmented MP4 via -c copy.
    let req_remux = format!(
        "GET /api/media/{mp4_id}?mode=remux HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (h, body) = send_http_bytes(addr, req_remux.as_bytes()).await;
    let h_low = h.to_ascii_lowercase();
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    assert!(h_low.contains("content-type: video/mp4"), "{h}");
    assert!(h_low.contains("x-waboocast-stream-mode: remux"), "{h}");
    assert!(
        body.windows(4).any(|w| w == b"ftyp") && body.windows(4).any(|w| w == b"moov"),
        "expected fragmented MP4 atoms in remuxed stream ({} bytes)",
        body.len()
    );

    // A player without an H.264 decoder gets the same mode over HTTP and WebSocket.
    let caps = "X-WabooCast-Video-Caps: hevc:main:41:1920:1088\r\n";
    let caps_range = format!("{caps}Range: bytes=100-\r\n");
    for (extra, expected) in [("", "direct"), (caps, "transcode"), (&caps_range, "direct")] {
        let request = format!(
            "HEAD /api/media/{mp4_id} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\n{extra}Connection: close\r\n\r\n"
        );
        let (h, _) = send_http(addr, request.as_bytes()).await;
        let converted = h.to_ascii_lowercase().contains("x-waboocast-stream-mode: transcode");
        assert_eq!(converted, expected == "transcode", "{h}");
    }
    for (extra, expected) in [("", "direct"), (caps, "transcode")] {
        let mut ws = WsTestClient::connect_with(addr, &token, extra).await;
        let state = ws.read_text_json().await;
        assert_eq!(state["queue"]["items"][1]["stream_mode"], expected, "{state}");
    }

    // Recovery from an audio failure re-encodes the MP3 that a conversion would copy.
    // HTTP/1.0 avoids chunked framing in the saved file.
    let recovered = TestDir::new("audio_recovery");
    for (query, codec) in [("mode=transcode", "mp3"), ("mode=transcode&audio_codec=aac", "aac")] {
        let request = format!(
            "GET /api/media/{avi_id}?{query} HTTP/1.0\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\n\r\n"
        );
        let (h, body) = send_http_bytes(addr, request.as_bytes()).await;
        assert!(h.contains(" 200 OK"), "{h}");
        let output = recovered.0.join(format!("{codec}.mp4"));
        fs::write(&output, body).unwrap();
        let info = media::probe_file(&output).await.expect("probe recovered stream");
        assert_eq!(info.audio_tracks[0].codec, codec);
    }

    // Zero temp files created on disk by the server.
    let files_after = fs::read_dir(&dir.0).expect("read dir").count();
    assert_eq!(files_after, files_before);

    server.abort();
}

#[tokio::test]
async fn subtitle_http_lifecycle_and_live_ws_toggle() {
    let (addr, server) = spawn_test_server("654321", vec![]).await;
    let (_, pair_body) = post_pair(addr, "654321").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Empty or unrecognized payload -> 400.
    let bad_req = format!(
        "POST /api/subtitles HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Length: 11\r\nConnection: close\r\n\r\nnot-a-sub!!"
    );
    let (h, _) = send_http(addr, bad_req.as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 400 Bad Request"), "{h}");

    // Upload .srt external subtitle.
    let srt = "1\n00:00:00,000 --> 00:00:02,000\nHola mundo\n";
    let srt_req = format!(
        "POST /api/subtitles?label=Spanish%20SRT&lang=spa HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{srt}",
        srt.len()
    );
    let (h, body) = send_http(addr, srt_req.as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let srt_json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let srt_id = srt_json["id"].as_str().unwrap().to_string();
    assert_eq!(srt_json["format"], "srt");
    assert_eq!(srt_json["label"], "Spanish SRT");
    assert_eq!(srt_json["language"], "spa");
    assert_eq!(srt_json["complex_ass"], false);
    assert!(srt_json.get("content").is_none());

    // Upload complex .ass external subtitle.
    let complex_ass = "[Script Info]\nScriptType: v4.00+\n[Fonts]\nfontname: Custom.ttf\n[Events]\nDialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{\\move(0,0,100,100)\\t(0,500,\\fscx120)}Animado\n";
    let ass_req = format!(
        "POST /api/subtitles?label=Anime%20ASS&lang=spa HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{complex_ass}",
        complex_ass.len()
    );
    let (h, body) = send_http(addr, ass_req.as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let ass_json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let ass_id = ass_json["id"].as_str().unwrap().to_string();
    assert_eq!(ass_json["format"], "ass");
    assert_eq!(ass_json["complex_ass"], true);

    // List external subtitles (must not leak raw content).
    let (h, body) = authed_http(addr, "GET", "/api/subtitles", &token, None).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    assert!(!body.contains("Hola mundo") && !body.contains("Animado"));
    let list: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 2);

    // Fetch raw subtitle by UUID.
    let (h, body) = authed_http(
        addr,
        "GET",
        &format!("/api/subtitles/{ass_id}"),
        &token,
        None,
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    assert!(h.to_ascii_lowercase().contains("content-type: text/x-ssa"));
    assert_eq!(body, complex_ass);
    for (query, status) in [("start_ms=1500", "200 OK"), ("start_ms=x", "400 Bad Request")] {
        let path = format!("/api/subtitles/{ass_id}?{query}");
        let (h, body) = authed_http(addr, "GET", &path, &token, None).await;
        assert!(h.starts_with(&format!("HTTP/1.1 {status}")), "{h}");
        assert_eq!(body.contains("0:00:00.00,0:00:00.50"), status == "200 OK", "{body}");
    }

    // Reject unknown and non-UUID IDs with 404.
    for bad_id in [
        "00000000-0000-4000-8000-000000000000",
        "not-a-uuid",
        "..%2Fsecret",
    ] {
        let (h, _) = authed_http(
            addr,
            "GET",
            &format!("/api/subtitles/{bad_id}"),
            &token,
            None,
        )
        .await;
        assert!(h.starts_with("HTTP/1.1 404 Not Found"), "{bad_id}: {h}");
    }

    // Connect WS client and consume initial queue_state + subtitle_state.
    let mut ws = WsTestClient::connect(addr, &token).await;
    assert_eq!(ws.read_text_json().await["type"], "queue_state");
    let init_sub = ws.read_text_json().await;
    assert_eq!(init_sub["type"], "subtitle_state");
    assert_eq!(init_sub["subtitle"]["enabled"], false);
    assert_eq!(ws.read_text_json().await["type"], "playback_state");

    // PUT /api/subtitles/state enables complex ASS with burn_in and broadcasts over WS.
    let put_body = serde_json::json!({
        "enabled": true,
        "source": { "kind": "external", "id": ass_id },
        "burn_in": true
    })
    .to_string();
    let (h, _) = authed_http(
        addr,
        "PUT",
        "/api/subtitles/state",
        &token,
        Some(&put_body),
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");

    let ws_msg = ws.read_text_json().await;
    assert_eq!(ws_msg["type"], "subtitle_state");
    assert_eq!(ws_msg["subtitle"]["enabled"], true);
    assert_eq!(ws_msg["subtitle"]["burn_in"], true);
    assert_eq!(ws_msg["subtitle"]["source"]["id"], ass_id);

    // Live toggle off and back on via WS subtitle_set without breaking the session.
    ws.send_text(
        &serde_json::json!({
            "type": "subtitle_set",
            "enabled": false,
            "source": { "kind": "external", "id": ass_id },
            "burn_in": false
        })
        .to_string(),
    )
    .await;
    let toggled_off = ws.read_text_json().await;
    assert_eq!(toggled_off["type"], "subtitle_state");
    assert_eq!(toggled_off["subtitle"]["enabled"], false);

    // Invalid source over WS returns error without closing the socket.
    ws.send_text(
        &serde_json::json!({
            "type": "subtitle_set",
            "enabled": true,
            "source": { "kind": "external", "id": "00000000-0000-4000-8000-000000000000" },
            "burn_in": false
        })
        .to_string(),
    )
    .await;
    let ws_err = ws.read_text_json().await;
    assert_eq!(ws_err["type"], "error");

    // Switch to SRT over WS still works on the same session.
    ws.send_text(
        &serde_json::json!({
            "type": "subtitle_set",
            "enabled": true,
            "source": { "kind": "external", "id": srt_id },
            "burn_in": false
        })
        .to_string(),
    )
    .await;
    let toggled_srt = ws.read_text_json().await;
    assert_eq!(toggled_srt["type"], "subtitle_state");
    assert_eq!(toggled_srt["subtitle"]["enabled"], true);
    assert_eq!(toggled_srt["subtitle"]["source"]["id"], srt_id);

    // Deleting the currently active subtitle clears selection and broadcasts subtitle_state.
    let (h, _) = authed_http(
        addr,
        "DELETE",
        &format!("/api/subtitles/{srt_id}"),
        &token,
        None,
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");

    let cleared = ws.read_text_json().await;
    assert_eq!(cleared["type"], "subtitle_state");
    assert_eq!(cleared["subtitle"]["enabled"], false);
    assert!(cleared["subtitle"]["source"].is_null());

    server.abort();
}

#[tokio::test]
async fn real_ffmpeg_embedded_ass_extraction_and_gpu_burn_in() {
    let dir = TestDir::new("sub_ffmpeg");
    let nested = dir.0.join("Test [1]");
    fs::create_dir_all(&nested).expect("create bracketed dir");

    let ass_file = nested.join("source.ass");
    let ass_content = "\
[Script Info]
ScriptType: v4.00+
PlayResX: 256
PlayResY: 144

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Arial,18,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.00,0:00:00.50,Default,,0,0,0,,{\\pos(128,72)\\fad(50,50)}Hola ASS
";
    fs::write(&ass_file, ass_content).expect("write ass");

    let sample_mkv = nested.join("subbed.mkv");
    let generated = tokio::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x144:d=0.5",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=stereo",
            "-i",
        ])
        .arg(&ass_file)
        .args([
            "-t",
            "0.5",
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-map",
            "2:s:0",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-c:s",
            "ass",
            "-metadata:s:s:0",
            "language=spa",
        ])
        .arg(&sample_mkv)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;

    let Ok(status) = generated else {
        return;
    };
    if !status.success() {
        return;
    }

    let detected = transcode::detect_hw_encoder().await;
    let (addr, server) =
        spawn_test_server_with_encoder("271828", vec![sample_mkv], detected).await;
    let (_, pair_body) = post_pair(addr, "271828").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, q_body) = authed_http(addr, "GET", "/api/queue", &token, None).await;
    let q_json: serde_json::Value = serde_json::from_str(&q_body).unwrap();
    let media_id = q_json["items"][0]["id"].as_str().unwrap().to_string();
    let sub_tracks = q_json["items"][0]["media"]["subtitle_tracks"]
        .as_array()
        .expect("subtitle_tracks");
    assert_eq!(sub_tracks.len(), 1);
    let track_index = sub_tracks[0]["index"].as_u64().unwrap() as usize;

    // 1. Extract embedded ASS track on the fly in RAM.
    let (h, extracted) = authed_http(
        addr,
        "GET",
        &format!("/api/media/{media_id}/subtitles/{track_index}"),
        &token,
        None,
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    assert!(h.to_ascii_lowercase().contains("content-type: text/x-ssa"));
    assert!(extracted.contains("Hola ASS"), "extracted: {extracted}");

    // 2. GPU-accelerated burn-in using embedded sub_track.
    let req_embedded = format!(
        "GET /api/media/{media_id}?sub_track={track_index}&burn_in=true HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (h, body) = send_http_bytes(addr, req_embedded.as_bytes()).await;
    let h_low = h.to_ascii_lowercase();
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    assert!(h_low.contains("x-waboocast-stream-mode: transcode"), "{h}");
    assert!(h_low.contains("x-waboocast-subtitles: burn-in"), "{h}");
    assert!(
        h_low.contains(&format!("x-waboocast-encoder: {}", detected.as_str())),
        "{h}"
    );
    assert!(
        body.windows(4).any(|w| w == b"ftyp") && body.windows(4).any(|w| w == b"moov"),
        "expected valid fMP4 for embedded burn-in ({} bytes)",
        body.len()
    );

    // 3. GPU-accelerated burn-in using uploaded external sub_id + temp file cleanup check.
    let upload_req = format!(
        "POST /api/subtitles?format=ass HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ass_content}",
        ass_content.len()
    );
    let (h, up_body) = send_http(addr, upload_req.as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let sub_id = serde_json::from_str::<serde_json::Value>(&up_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let req_ext = format!(
        "GET /api/media/{media_id}?sub_id={sub_id}&burn_in=true HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (h, body) = send_http_bytes(addr, req_ext.as_bytes()).await;
    let h_low = h.to_ascii_lowercase();
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    assert!(h_low.contains("x-waboocast-stream-mode: transcode"), "{h}");
    assert!(h_low.contains("x-waboocast-subtitles: burn-in"), "{h}");
    assert!(
        body.windows(4).any(|w| w == b"ftyp") && body.windows(4).any(|w| w == b"moov"),
        "expected valid fMP4 for external burn-in ({} bytes)",
        body.len()
    );

    // Allow Drop to finish on the server task and confirm temp file is cleaned up.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let prefix = format!("waboocast-sub-{sub_id}-");
    let leaked = fs::read_dir(std::env::temp_dir())
        .expect("read temp_dir")
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(&prefix)
        });
    assert!(!leaked, "temporary external subtitle file was not cleaned up");

    server.abort();
}

#[tokio::test]
async fn real_ffmpeg_video_thumbnail_cache_auth_and_eviction() {
    let dir = TestDir::new("thumb_video");
    let sample_mp4 = dir.0.join("clip.mp4");
    let generated = tokio::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=640x360:d=3",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&sample_mp4)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;

    let Ok(status) = generated else {
        return;
    };
    if !status.success() {
        return;
    }

    let thumbnails = ThumbnailCache::with_default_budget();
    let state = AppState {
        queue: QueueState::from_paths(&[sample_mp4])
            .await
            .expect("valid test video"),
        playback: PlaybackStateStore::new(),
        subtitles: SubtitleState::new(),
        series_prefs: series::SeriesPrefsStore::in_memory(),
        thumbnails: thumbnails.clone(),
        auth: AuthState::new("314159".to_string()),
        hw_encoder: tokio::sync::watch::channel(Some(HwEncoder::Libx264)).1,
        http_port: 8080,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            build_router(state).into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let (_, pair_body) = post_pair(addr, "314159").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, q_body) = authed_http(addr, "GET", "/api/queue", &token, None).await;
    let q_json: serde_json::Value = serde_json::from_str(&q_body).unwrap();
    let media_id = q_json["items"][0]["id"].as_str().unwrap().to_string();
    let thumb_url = q_json["items"][0]["thumbnail_url"].as_str().unwrap();
    assert_eq!(thumb_url, format!("/api/media/{media_id}/thumbnail"));

    // Unauthenticated request -> 401.
    let unauth_req = format!(
        "GET {thumb_url} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    );
    let (h, _) = send_http_bytes(addr, unauth_req.as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 401 Unauthorized"), "{h}");

    // Unknown UUID and traversal ID -> 404.
    for bad_path in [
        "/api/media/00000000-0000-4000-8000-000000000000/thumbnail",
        "/api/media/..%2F..%2Fetc%2Fpasswd/thumbnail",
    ] {
        let (h, _) = authed_http(addr, "GET", bad_path, &token, None).await;
        assert!(h.starts_with("HTTP/1.1 404 Not Found"), "{bad_path}: {h}");
    }

    // First request -> 200 OK, JPEG, cache miss.
    let req = format!(
        "GET {thumb_url} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (h1, body1) = send_http_bytes(addr, req.as_bytes()).await;
    let h1_low = h1.to_ascii_lowercase();
    assert!(h1.starts_with("HTTP/1.1 200 OK"), "{h1}");
    assert!(h1_low.contains("content-type: image/jpeg"), "{h1}");
    assert!(
        h1_low.contains("cache-control: private, max-age=3600"),
        "{h1}"
    );
    assert!(h1_low.contains("x-waboocast-thumbnail-cache: miss"), "{h1}");
    assert!(body1.starts_with(&[0xFF, 0xD8]), "expected JPEG magic bytes");
    assert_eq!(thumbnails.stats(), (1, body1.len()));

    // Second request -> 200 OK, cache hit, identical bytes.
    let (h2, body2) = send_http_bytes(addr, req.as_bytes()).await;
    let h2_low = h2.to_ascii_lowercase();
    assert!(h2.starts_with("HTTP/1.1 200 OK"), "{h2}");
    assert!(h2_low.contains("x-waboocast-thumbnail-cache: hit"), "{h2}");
    assert_eq!(body1, body2);

    // Deleting item from queue evicts its cached thumbnail from RAM.
    let (h_del, _) = authed_http(
        addr,
        "DELETE",
        &format!("/api/queue/{media_id}"),
        &token,
        None,
    )
    .await;
    assert!(h_del.starts_with("HTTP/1.1 200 OK"), "{h_del}");
    assert_eq!(thumbnails.stats(), (0, 0));

    let (h_after, _) = send_http_bytes(addr, req.as_bytes()).await;
    assert!(h_after.starts_with("HTTP/1.1 404 Not Found"), "{h_after}");

    server.abort();
}

#[tokio::test]
async fn real_ffmpeg_mp3_embedded_cover_art_extraction_and_cache() {
    let dir = TestDir::new("thumb_mp3");
    let cover_jpg = dir.0.join("cover.jpg");
    let mp3_with_cover = dir.0.join("track_cover.mp3");
    let mp3_no_cover = dir.0.join("track_plain.mp3");

    let cover_ok = tokio::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=300x300:d=1",
            "-frames:v",
            "1",
        ])
        .arg(&cover_jpg)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;
    let Ok(st) = cover_ok else { return };
    if !st.success() {
        return;
    }

    let with_cover_ok = tokio::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=stereo",
            "-i",
        ])
        .arg(&cover_jpg)
        .args([
            "-t",
            "1",
            "-map",
            "0:a",
            "-map",
            "1:v",
            "-c:a",
            "libmp3lame",
            "-c:v",
            "copy",
            "-id3v2_version",
            "3",
            "-disposition:v:0",
            "attached_pic",
        ])
        .arg(&mp3_with_cover)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;
    let Ok(st) = with_cover_ok else { return };
    if !st.success() {
        return;
    }

    let plain_ok = tokio::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=stereo",
            "-t",
            "1",
            "-c:a",
            "libmp3lame",
        ])
        .arg(&mp3_no_cover)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;
    let Ok(st) = plain_ok else { return };
    if !st.success() {
        return;
    }

    let (addr, server) =
        spawn_test_server("654321", vec![mp3_with_cover, mp3_no_cover]).await;
    let (_, pair_body) = post_pair(addr, "654321").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, q_body) = authed_http(addr, "GET", "/api/queue", &token, None).await;
    let q_json: serde_json::Value = serde_json::from_str(&q_body).unwrap();
    let cover_id = q_json["items"][0]["id"].as_str().unwrap();
    let plain_id = q_json["items"][1]["id"].as_str().unwrap();

    let req_cover = format!(
        "GET /api/media/{cover_id}/thumbnail HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let (h1, body1) = send_http_bytes(addr, req_cover.as_bytes()).await;
    assert!(h1.starts_with("HTTP/1.1 200 OK"), "{h1}");
    assert!(h1.to_ascii_lowercase().contains("content-type: image/jpeg"), "{h1}");
    assert!(h1.to_ascii_lowercase().contains("x-waboocast-thumbnail-cache: miss"), "{h1}");
    assert!(body1.starts_with(&[0xFF, 0xD8]), "expected JPEG magic bytes");

    let (h2, body2) = send_http_bytes(addr, req_cover.as_bytes()).await;
    assert!(h2.starts_with("HTTP/1.1 200 OK"), "{h2}");
    assert!(h2.to_ascii_lowercase().contains("x-waboocast-thumbnail-cache: hit"), "{h2}");
    assert_eq!(body1, body2);

    // Plain audio without embedded cover art -> 404 JSON.
    let (h_plain, plain_body) = authed_http(
        addr,
        "GET",
        &format!("/api/media/{plain_id}/thumbnail"),
        &token,
        None,
    )
    .await;
    assert!(h_plain.starts_with("HTTP/1.1 404 Not Found"), "{h_plain}");
    assert!(plain_body.contains("thumbnail not available"), "{plain_body}");

    server.abort();
}

#[tokio::test]
async fn playback_http_commands_and_ws_bidirectional_sync_under_300ms() {
    use std::time::{Duration, Instant};

    let (addr, server) = spawn_test_server("556677", vec![]).await;
    let (_, pair_body) = post_pair(addr, "556677").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Auth required on GET /api/playback and POST /api/playback/command.
    let (h, _) = send_http(
        addr,
        b"GET /api/playback HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 401 Unauthorized"), "{h}");

    let unauth_cmd = r#"{"type":"playback_toggle"}"#;
    let unauth_req = format!(
        "POST /api/playback/command HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        unauth_cmd.len(),
        unauth_cmd
    );
    let (h, _) = send_http(addr, unauth_req.as_bytes()).await;
    assert!(h.starts_with("HTTP/1.1 401 Unauthorized"), "{h}");

    // Invalid speed and volume return 400.
    for bad in [
        r#"{"type":"set_speed","speed":0.1}"#,
        r#"{"type":"set_speed","speed":5.0}"#,
        r#"{"type":"set_volume","volume":101}"#,
    ] {
        let (h, _) =
            authed_http(addr, "POST", "/api/playback/command", &token, Some(bad)).await;
        assert!(h.starts_with("HTTP/1.1 400 Bad Request"), "body={bad} -> {h}");
    }

    let (offline, _) = authed_http(addr, "POST", "/api/playback/command", &token, Some(r#"{"type":"playback_pause"}"#)).await;
    assert!(offline.starts_with("HTTP/1.1 503"), "{offline}");
    // Connect player and PC WS clients; consume initial snapshots.
    let mut player_ws = WsTestClient::connect(addr, &format!("{token}&role=player")).await;
    let mut pc_ws = WsTestClient::connect(addr, &token).await;
    for ws in [&mut player_ws, &mut pc_ws] {
        assert_eq!(ws.read_text_json().await["type"], "queue_state");
        assert_eq!(ws.read_text_json().await["type"], "subtitle_state");
        let init_pb = ws.read_text_json().await;
        assert_eq!(init_pb["type"], "playback_state");
        assert_eq!(init_pb["playback"]["playing"], false);
        assert_eq!(init_pb["playback"]["speed"], 1.0);
        assert_eq!(init_pb["playback"]["volume"], 100);
    }

    pc_ws.send_text(r#"{"type":"command","command_id":"test1","command":{"type":"seek_relative","delta_ms":10000}}"#).await;
    let tracked = player_ws.read_text_json().await;
    assert_eq!(tracked["command_id"], "test1");
    assert_eq!(tracked["delta_ms"], 10000);
    player_ws.send_text(r#"{"type":"command_ack","command_id":"test1"}"#).await;
    assert_eq!(pc_ws.read_text_json().await["type"], "command_ack");

    // HTTP commands broadcast to connected WS client in < 300ms.
    let commands = [
        (r#"{"type":"seek_relative","delta_ms":3000}"#, "seek_relative"),
        (r#"{"type":"set_speed","speed":2.0}"#, "set_speed"),
        (r#"{"type":"set_volume","volume":50}"#, "set_volume"),
        (r#"{"type":"seek","position_ms":30000}"#, "seek"),
        (r#"{"type":"playback_toggle"}"#, "playback_toggle"),
    ];
    for (payload, expected_type) in commands {
        let start = Instant::now();
        let (h, body) =
            authed_http(addr, "POST", "/api/playback/command", &token, Some(payload)).await;
        assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
        assert_eq!(serde_json::from_str::<serde_json::Value>(&body).unwrap()["ok"], true);

        let received = tokio::time::timeout(Duration::from_millis(300), player_ws.read_text_json())
            .await
            .expect("command arrived within 300ms");
        assert!(start.elapsed() < Duration::from_millis(300));
        assert_eq!(received["type"], expected_type);
        let _ = pc_ws.read_text_json().await;
    }

    // Remote command over WS reaches player in < 300ms.
    let start = Instant::now();
    pc_ws
        .send_text(r#"{"type":"seek_relative","delta_ms":-3000}"#)
        .await;
    let received = tokio::time::timeout(Duration::from_millis(300), player_ws.read_text_json())
        .await
        .expect("WS command arrived within 300ms");
    assert!(start.elapsed() < Duration::from_millis(300));
    assert_eq!(received["type"], "seek_relative");
    assert_eq!(received["delta_ms"], -3000);
    let _ = pc_ws.read_text_json().await;

    // Player playback_report updates GET /api/playback and broadcasts playback_state in < 300ms.
    let report = serde_json::json!({
        "type": "playback_report",
        "playing": true,
        "buffering": false,
        "position_ms": 33000,
        "duration_ms": 120000,
        "speed": 2.0,
        "volume": 50,
        "current_id": "item-abc"
    })
    .to_string();
    let start = Instant::now();
    player_ws.send_text(&report).await;

    let state_msg = tokio::time::timeout(Duration::from_millis(300), pc_ws.read_text_json())
        .await
        .expect("playback_state arrived within 300ms");
    assert!(start.elapsed() < Duration::from_millis(300));
    assert_eq!(state_msg["type"], "playback_state");
    assert_eq!(state_msg["playback"]["playing"], true);
    assert_eq!(state_msg["playback"]["position_ms"], 33000);
    assert_eq!(state_msg["playback"]["duration_ms"], 120000);
    assert_eq!(state_msg["playback"]["speed"], 2.0);
    assert_eq!(state_msg["playback"]["volume"], 50);
    assert_eq!(state_msg["playback"]["current_id"], "item-abc");
    assert!(state_msg["playback"]["updated_at_ms"].as_u64().unwrap() > 0);

    let (h, pb_body) = authed_http(addr, "GET", "/api/playback", &token, None).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let pb_json: serde_json::Value = serde_json::from_str(&pb_body).unwrap();
    assert_eq!(pb_json["playing"], true);
    assert_eq!(pb_json["position_ms"], 33000);
    assert_eq!(pb_json["speed"], 2.0);
    assert_eq!(pb_json["volume"], 50);
    assert_eq!(pb_json["current_id"], "item-abc");

    server.abort();
}

#[tokio::test]
async fn embedded_web_ui_assets_are_public_with_security_headers() {
    let (addr, server) = spawn_test_server("123456", vec![]).await;

    let (h, body) = send_http(
        addr,
        b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let h_low = h.to_ascii_lowercase();
    assert!(h_low.contains("content-type: text/html; charset=utf-8"), "{h}");
    assert!(h_low.contains("x-content-type-options: nosniff"), "{h}");
    assert!(
        h_low.contains("content-security-policy: default-src 'self'"),
        "{h}"
    );
    assert!(body.contains("WabooCast"));
    assert!(body.contains("id=\"pair-form\""));
    assert!(body.contains("id=\"seek-slider\""));

    let (h_css, body_css) = send_http(
        addr,
        b"GET /app.css HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(h_css.starts_with("HTTP/1.1 200 OK"), "{h_css}");
    let h_css_low = h_css.to_ascii_lowercase();
    assert!(
        h_css_low.contains("content-type: text/css; charset=utf-8"),
        "{h_css}"
    );
    assert!(h_css_low.contains("x-content-type-options: nosniff"), "{h_css}");
    assert!(body_css.contains(":focus-visible"));

    let (h_js, body_js) = send_http(
        addr,
        b"GET /app.js HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(h_js.starts_with("HTTP/1.1 200 OK"), "{h_js}");
    let h_js_low = h_js.to_ascii_lowercase();
    assert!(
        h_js_low.contains("content-type: application/javascript; charset=utf-8"),
        "{h_js}"
    );
    assert!(h_js_low.contains("x-content-type-options: nosniff"), "{h_js}");
    assert!(body_js.contains("/api/pair"));
    assert!(body_js.contains("/api/logout"));
    assert!(body_js.contains("/api/files/pick"));

    server.abort();
}

#[tokio::test]
async fn logout_revokes_session_token_and_blocks_further_requests() {
    let (addr, server) = spawn_test_server("246810", vec![]).await;
    let (_, pair_body) = post_pair(addr, "246810").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let (h, _) = authed_http(addr, "GET", "/api/auth/verify", &token, None).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");

    let (h_out, out_body) = authed_http(addr, "POST", "/api/logout", &token, None).await;
    assert!(h_out.starts_with("HTTP/1.1 200 OK"), "{h_out}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out_body).unwrap()["ok"],
        true
    );

    let (h_after, _) = authed_http(addr, "GET", "/api/auth/verify", &token, None).await;
    assert!(h_after.starts_with("HTTP/1.1 401 Unauthorized"), "{h_after}");

    server.abort();
}

#[tokio::test]
async fn player_connected_tracks_android_ws_role_and_disconnect() {
    let (addr, server) = spawn_test_server("135790", vec![]).await;
    let (_, pair_body) = post_pair(addr, "135790").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Initially no Android TV player connected even when a controller WS connects.
    let mut controller_ws = WsTestClient::connect(addr, &token).await;
    assert_eq!(controller_ws.read_text_json().await["type"], "queue_state");
    assert_eq!(controller_ws.read_text_json().await["type"], "subtitle_state");
    let init_pb = controller_ws.read_text_json().await;
    assert_eq!(init_pb["playback"]["player_connected"], false);

    // Connect an Android TV player via /ws?role=player.
    let mut player_stream = TcpStream::connect(addr).await.expect("connect player");
    let req = format!(
        "GET /ws?role=player HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    player_stream.write_all(req.as_bytes()).await.unwrap();
    let mut resp_buf = [0u8; 512];
    let n = player_stream.read(&mut resp_buf).await.unwrap();
    assert!(String::from_utf8_lossy(&resp_buf[..n]).starts_with("HTTP/1.1 101"));

    let connected_ev = controller_ws.read_text_json().await;
    assert_eq!(connected_ev["type"], "playback_state");
    assert_eq!(connected_ev["playback"]["player_connected"], true);

    // Dropping the Android player socket flips player_connected back to false.
    drop(player_stream);
    let disconnected_ev = controller_ws.read_text_json().await;
    assert_eq!(disconnected_ev["type"], "playback_state");
    assert_eq!(disconnected_ev["playback"]["player_connected"], false);

    server.abort();
}

#[tokio::test]
async fn pair_local_succeeds_from_loopback_and_returns_pin() {
    let (addr, server) = spawn_test_server("654321", vec![]).await;

    let (headers, body) = send_http(
        addr,
        b"POST /api/pair/local HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(headers.starts_with("HTTP/1.1 200 OK"), "{headers}");
    let json: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");
    let token = json["token"].as_str().expect("token");
    assert_eq!(token.len(), 64);
    assert_eq!(json["pin"].as_str(), Some("654321"));

    let (q_headers, _) = authed_http(addr, "GET", "/api/queue", token, None).await;
    assert!(q_headers.starts_with("HTTP/1.1 200 OK"), "{q_headers}");

    assert!(auth::is_loopback_ip("127.0.0.1".parse().unwrap()));
    assert!(auth::is_loopback_ip("::1".parse().unwrap()));
    assert!(auth::is_loopback_ip("::ffff:127.0.0.1".parse().unwrap()));
    assert!(!auth::is_loopback_ip("192.168.1.50".parse().unwrap()));

    server.abort();
}

#[tokio::test]
async fn connect_info_requires_auth_and_returns_ios_qr_url() {
    let (addr, server) = spawn_test_server("778899", vec![]).await;

    let (h_unauth, _) = send_http(
        addr,
        b"GET /api/connect-info HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(h_unauth.starts_with("HTTP/1.1 401 Unauthorized"), "{h_unauth}");

    let (_, pair_body) = post_pair(addr, "778899").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let (h, body) = authed_http(addr, "GET", "/api/connect-info", &token, None).await;
    assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let url = json["url"].as_str().unwrap();
    let qr_url = json["qr_url"].as_str().unwrap();
    assert!(url.starts_with("http://"), "{url}");
    assert_eq!(qr_url, format!("{url}/#pin=778899"));
    assert_eq!(json["mdns_service"], mdns::MDNS_SERVICE_TYPE);

    server.abort();
}

#[tokio::test]
async fn scan_local_subtitles_discovers_sidecar_srt_and_ass_idempotently() {
    let dir = std::env::temp_dir().join(format!(
        "waboocast-subscan-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let video = dir.join("episode01.mp4");
    let srt = dir.join("episode01.es.srt");
    let ass = dir.join("episode01.ass");
    std::fs::write(&video, b"fake mp4").unwrap();
    std::fs::write(
        &srt,
        "1\n00:00:01,000 --> 00:00:03,000\nHola mundo\n",
    )
    .unwrap();
    std::fs::write(
        &ass,
        "[Script Info]\nTitle: Test\n[Events]\nDialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\pos(100,100)}Hola\n",
    )
    .unwrap();

    let (addr, server) = spawn_test_server("445566", vec![video]).await;
    let (_, pair_body) = post_pair(addr, "445566").await;
    let token = serde_json::from_str::<serde_json::Value>(&pair_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, q_body) = authed_http(addr, "GET", "/api/queue", &token, None).await;
    let q_json: serde_json::Value = serde_json::from_str(&q_body).unwrap();
    let media_id = q_json["items"][0]["id"].as_str().unwrap();

    // First scan finds both .srt and .ass (matching stem).
    let (h1, scan1) = authed_http(
        addr,
        "POST",
        &format!("/api/media/{media_id}/subtitles/scan"),
        &token,
        None,
    )
    .await;
    assert!(h1.starts_with("HTTP/1.1 200 OK"), "{h1}");
    let j1: serde_json::Value = serde_json::from_str(&scan1).unwrap();
    let subs1 = j1["subtitles"].as_array().unwrap();
    assert_eq!(subs1.len(), 2, "{scan1}");

    // Second scan is idempotent (no duplicate external subtitles registered).
    let (h2, scan2) = authed_http(
        addr,
        "POST",
        &format!("/api/media/{media_id}/subtitles/scan"),
        &token,
        None,
    )
    .await;
    assert!(h2.starts_with("HTTP/1.1 200 OK"), "{h2}");
    let j2: serde_json::Value = serde_json::from_str(&scan2).unwrap();
    assert_eq!(j2["subtitles"].as_array().unwrap().len(), 2, "{scan2}");

    let (_, list_body) = authed_http(
        addr,
        "GET",
        &format!("/api/subtitles?media_id={media_id}"),
        &token,
        None,
    )
    .await;
    let list_json: serde_json::Value = serde_json::from_str(&list_body).unwrap();
    assert_eq!(list_json.as_array().unwrap().len(), 2);

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn udp_discovery_responder_replies_with_http_port_and_ignores_noise() {
    let responder_socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind responder");
    let responder_addr = responder_socket.local_addr().expect("responder addr");
    let task = tokio::spawn(run_discovery_responder(responder_socket, 8080));

    let client = UdpSocket::bind("127.0.0.1:0").await.expect("bind client");
    client
        .send_to(b"RANDOM_NOISE", responder_addr)
        .await
        .expect("send noise");
    client
        .send_to(DISCOVERY_REQUEST.as_bytes(), responder_addr)
        .await
        .expect("send probe");

    let mut buf = [0u8; 64];
    let (len, _) = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        client.recv_from(&mut buf),
    )
    .await
    .expect("discovery reply timeout")
    .expect("recv");
    assert_eq!(&buf[..len], b"WABOOCAST_SERVER:8080");

    task.abort();
}

#[tokio::test]
async fn closing_the_server_requires_authentication_and_confirmation() {
    let (addr, server) = spawn_test_server("246810", vec![]).await;
    let (_, body) = post_pair(addr, "246810").await;
    let pair: serde_json::Value = serde_json::from_str(&body).unwrap();
    let token = pair["token"].as_str().unwrap();
    let (h, _) = authed_http(addr, "POST", "/api/shutdown", "invalid", None).await;
    assert!(h.starts_with("HTTP/1.1 401"));
    let (h, _) = authed_http(addr, "POST", "/api/shutdown", token, None).await;
    assert!(h.starts_with("HTTP/1.1 403"));
    server.abort();
}
