use super::{Exposure, Harness, INDEX, OWNER_LOGIN, TAIL_HOST, TestResult, WASM, access, harness};
use std::error::Error;
use std::fmt::Write;
use std::os::unix::fs::symlink;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[tokio::test]
async fn local_serves_index_and_wasm_but_not_files_outside_the_publish_root() -> TestResult {
    let h = harness(Exposure::Local).await?;
    let host = h.addr.to_string();
    let root = h.dir.path().join("public");
    let outside = h.dir.path().join("private");
    std::fs::create_dir(&outside)?;
    std::fs::write(outside.join("data.txt"), b"unpublished")?;
    symlink(outside.join("data.txt"), root.join("file-link.txt"))?;
    symlink(&outside, root.join("dir-link"))?;

    for (path, mime, expected) in [
        ("/", "text/html; charset=utf-8", INDEX),
        ("/assets/app%20build.wasm", "application/wasm", WASM),
    ] {
        let (headers, body) = get(&h, &host, path, &[("origin", "https://other.example")]).await?;
        assert!(headers.starts_with("HTTP/1.1 200 "), "{headers}");
        assert!(headers.contains(&format!("\r\ncontent-type: {mime}")));
        assert!(!headers.contains("\r\naccess-control-allow-origin:"));
        assert_eq!(body, expected);
    }
    for path in [
        "/%2e%2e/private/data.txt",
        "/assets/..%2f..%2fprivate/data.txt",
        "/file-link.txt",
        "/dir-link/data.txt",
    ] {
        let (headers, _) = get(&h, &host, path, &[]).await?;
        assert!(headers.starts_with("HTTP/1.1 404 "), "{path}: {headers}");
    }
    let (headers, _) = get(&h, "attacker.example", "/", &[]).await?;
    assert!(headers.starts_with("HTTP/1.1 403 "), "{headers}");
    Ok(())
}

#[tokio::test]
async fn tailnet_only_serves_configured_assets_to_the_owner_without_requiring_an_origin()
-> TestResult {
    let h = harness(Exposure::TailnetWeb).await?;
    for (path, expected) in [("/", INDEX), ("/assets/app%20build.wasm", WASM)] {
        for headers in [&[][..], &[(access::LOGIN_HEADER, "someone@else.com")]] {
            let (response, _) = get(&h, TAIL_HOST.1, path, headers).await?;
            assert!(response.starts_with("HTTP/1.1 403 "), "{path}: {response}");
        }
        let (headers, body) = get(&h, TAIL_HOST.1, path, &[OWNER_LOGIN]).await?;
        assert!(headers.starts_with("HTTP/1.1 200 "), "{path}: {headers}");
        assert_eq!(body, expected);
    }
    let ws_only = harness(Exposure::Tailnet).await?;
    let (response, _) = get(&ws_only, TAIL_HOST.1, "/", &[OWNER_LOGIN]).await?;
    assert!(response.starts_with("HTTP/1.1 404 "), "{response}");
    Ok(())
}

async fn get(
    h: &Harness,
    host: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<(String, Vec<u8>), Box<dyn Error>> {
    let mut conn = TcpStream::connect(h.addr).await?;
    let mut request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    for (name, value) in headers {
        write!(request, "{name}: {value}\r\n")?;
    }
    request.push_str("\r\n");
    conn.write_all(request.as_bytes()).await?;
    let mut reply = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), conn.read_to_end(&mut reply)).await??;
    let split = reply
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or("no HTTP response headers")?;
    let body = reply.split_off(split + 4);
    Ok((String::from_utf8(reply)?, body))
}
