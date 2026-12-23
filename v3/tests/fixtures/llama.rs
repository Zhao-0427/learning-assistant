use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    time::Duration,
};
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let dir = Path::new(&args[1]).parent().unwrap();
    let listener =
        TcpListener::bind(("127.0.0.1", args.last().unwrap().parse::<u16>().unwrap())).unwrap();
    fs::write(
        dir.join("argv"),
        format!("{}\n{}", std::process::id(), args.join("\n")),
    )
    .unwrap();
    // 仅测试夹具读取此文件；每个临时模型目录独立控制冷启响应。
    let unavailable = fs::read_to_string(dir.join("health_503_count"))
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut health_requests = 0;
    let mut ready = unavailable == 0;
    for mut s in listener.incoming().flatten() {
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        s.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut buf = vec![];
        let mut b = [0];
        while !buf.ends_with(b"\r\n\r\n") && buf.len() < 8192 {
            if s.read_exact(&mut b).is_err() {
                break;
            }
            buf.push(b[0])
        }
        if !buf.ends_with(b"\r\n\r\n") {
            continue;
        }
        let header = String::from_utf8_lossy(&buf);
        let authorized = header.lines().any(|line| {
            line == format!(
                "Authorization: Bearer {}",
                std::env::var("LLAMA_API_KEY").unwrap()
            )
        });
        let status = if !authorized {
            "403 Forbidden"
        } else if header.starts_with("GET /health HTTP/1.1\r\n") {
            health_requests += 1;
            fs::write(dir.join("health_requests"), health_requests.to_string()).unwrap();
            ready = health_requests > unavailable;
            if ready {
                "200 OK"
            } else {
                "503 Service Unavailable"
            }
        } else if header.starts_with("POST /v1/embeddings HTTP/1.1\r\n") {
            let length = header
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if length > 8192
                || std::io::copy(&mut (&mut s).take(length as u64), &mut std::io::sink()).ok()
                    != Some(length as u64)
            {
                continue;
            }
            if ready {
                "200 OK"
            } else {
                fs::write(dir.join("premature_embeddings"), "not ready").unwrap();
                "503 Service Unavailable"
            }
        } else {
            "404 Not Found"
        };
        let _ = write!(
            s,
            "HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        );
    }
}
