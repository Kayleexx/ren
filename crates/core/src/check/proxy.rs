use crate::web::public;
use std::{io, path::Path, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpStream, UnixListener, UnixStream},
    sync::Semaphore,
    task::{JoinHandle, JoinSet},
};

const REGISTRIES: [&str; 6] = [
    "pypi.org",
    "files.pythonhosted.org",
    "registry.npmjs.org",
    "crates.io",
    "index.crates.io",
    "static.crates.io",
];
const HEAD: usize = 8 * 1024;
const AT_ONCE: usize = 32;

pub(super) struct Proxy(JoinHandle<()>);

impl Drop for Proxy {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) fn serve(at: &Path) -> io::Result<Proxy> {
    let listener = UnixListener::bind(at)?;
    let local = cfg!(debug_assertions)
        .then(|| std::env::var("REN_TEST_REGISTRY").ok())
        .flatten();
    let local = Arc::new(local);
    Ok(Proxy(tokio::spawn(async move {
        let room = Arc::new(Semaphore::new(AT_ONCE));
        let mut open = JoinSet::new();
        while let Ok((client, _)) = listener.accept().await {
            while open.try_join_next().is_some() {}
            let Ok(place) = Arc::clone(&room).acquire_owned().await else {
                return;
            };
            let local = Arc::clone(&local);
            open.spawn(async move {
                let _place = place;
                let _ = tunnel(client, local.as_deref()).await;
            });
        }
    })))
}

async fn tunnel(mut client: UnixStream, local: Option<&str>) -> io::Result<()> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= HEAD {
            return Ok(());
        }
        head.push(client.read_u8().await?);
    }
    let head = String::from_utf8_lossy(&head);
    let mut words = head.split_whitespace();
    let (method, wanted) = (words.next(), words.next().unwrap_or_default());
    let server = match method {
        Some("CONNECT") => reach(wanted, local).await,
        _ => None,
    };
    let Some(mut server) = server else {
        let refused = "HTTP/1.1 403 Forbidden by Ren: only package registries\r\n\r\n";
        return client.write_all(refused.as_bytes()).await;
    };
    client
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await?;
    copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}

async fn reach(wanted: &str, local: Option<&str>) -> Option<TcpStream> {
    if local == Some(wanted) {
        return TcpStream::connect(wanted).await.ok();
    }
    let (host, port) = wanted.rsplit_once(':')?;
    if port != "443" || !REGISTRIES.contains(&host) {
        return None;
    }
    let found: Vec<_> = tokio::net::lookup_host((host, 443)).await.ok()?.collect();
    if found.iter().any(|address| !public(address.ip())) {
        return None;
    }
    TcpStream::connect(found.as_slice()).await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn only_registries_are_reached() -> Result<(), Box<dyn std::error::Error>> {
        let server = TcpListener::bind("127.0.0.1:0").await?;
        let own = server.local_addr()?.to_string();
        for wanted in [
            &*own,
            "example.com:443",
            "pypi.org:80",
            "pypi.org.example.com:443",
            "evil@pypi.org:443",
            "169.254.169.254:443",
        ] {
            assert!(reach(wanted, None).await.is_none(), "{wanted}");
        }
        let folder = tempfile::tempdir()?;
        let at = folder.path().join("p");
        let _proxy = serve(&at)?;
        let mut client = UnixStream::connect(&at).await?;
        client
            .write_all(format!("GET http://{own}/ HTTP/1.1\r\n\r\n").as_bytes())
            .await?;
        let mut said = String::new();
        client.read_to_string(&mut said).await?;
        assert!(said.starts_with("HTTP/1.1 403"), "{said}");
        assert!(reach(&own, Some(&own)).await.is_some());
        Ok(())
    }
}
