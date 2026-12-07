//! Downloadable recommendations, how they fit this machine, and downloads through Ollama.
//! Facts come from the official registry; nothing is fetched unless the user asks.

use super::ModelError;
use crate::resource;
use protocol::{Download, Fit, PullProgress};
use reqwest::{Client, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    time::Duration,
};

const REGISTRY: &str = "https://registry.ollama.ai/v2/library";
const REGISTRY_TIMEOUT: Duration = Duration::from_secs(8);
const CACHE_FILE: &str = "catalog.json";
/// Free space left over after a download.
const DISK_MARGIN: u64 = 2 << 30;
const GIB: u64 = 1 << 30;
const MAX_LINE: usize = 64 * 1024;

struct Entry {
    name: &'static str,
    bytes: u64,
    license: &'static str,
    about: &'static str,
    /// Oldest Ollama that can run it, as the registry declares.
    needs: Option<(u32, u32, u32)>,
}

const V030: Option<(u32, u32, u32)> = Some((0, 30, 0));
const APACHE: &str = "Apache 2.0";

/// Tool-capable builds checked against the registry on 2026-12-07, smallest first.
const BUILT_IN: [Entry; 8] = [
    Entry {
        name: "qwen3.5:0.8b",
        bytes: 1_322_069_277,
        license: APACHE,
        about: "tiny, for very small machines",
        needs: V030,
    },
    Entry {
        name: "granite4.2:3b",
        bytes: 2_244_023_965,
        license: APACHE,
        about: "IBM, small and quick",
        needs: None,
    },
    Entry {
        name: "qwen3.5:2b",
        bytes: 2_683_396_812,
        license: APACHE,
        about: "small general model",
        needs: V030,
    },
    Entry {
        name: "qwen3.5:4b",
        bytes: 3_324_173_934,
        license: APACHE,
        about: "balanced general model",
        needs: V030,
    },
    Entry {
        name: "lfm2.5:8b",
        bytes: 5_156_075_525,
        license: "LFM Open License 1.0",
        about: "built for tool calling",
        needs: V030,
    },
    Entry {
        name: "granite4.2:8b",
        bytes: 5_347_929_757,
        license: APACHE,
        about: "IBM, tools and code",
        needs: None,
    },
    Entry {
        name: "qwen3.5:9b",
        bytes: 6_550_825_550,
        license: APACHE,
        about: "stronger general model",
        needs: V030,
    },
    Entry {
        name: "qwen4:35b-a3b",
        bytes: 36_981_025_364,
        license: APACHE,
        about: "newest Qwen, for large machines",
        needs: Some((0, 40, 21)),
    },
];

/// What a user-requested refresh learned. A size of zero means the tag is gone.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Cache {
    sizes: BTreeMap<String, u64>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Machine {
    memory_total: Option<u64>,
    memory_available: Option<u64>,
    vram: Option<u64>,
    disk_free: Option<u64>,
    ollama: Option<(u32, u32, u32)>,
}

impl Machine {
    fn measure(ollama: Option<(u32, u32, u32)>) -> Self {
        let sample = resource::sample();
        Self {
            memory_total: sample.memory_total,
            memory_available: sample.memory_available,
            vram: resource::gpus().iter().filter_map(|g| g.vram_total).max(),
            disk_free: resource::disk_available(&storage_path()),
            ollama,
        }
    }
}

/// Where Ollama most likely keeps models, to check free space on the right filesystem.
fn storage_path() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    [
        std::env::var_os("OLLAMA_MODELS").map(PathBuf::from),
        Some(PathBuf::from("/usr/share/ollama/.ollama")),
        home.as_ref().map(|h| h.join(".ollama")),
        home,
    ]
    .into_iter()
    .flatten()
    .find(|path| path.exists())
    .unwrap_or_else(|| PathBuf::from("/"))
}

/// Weights, plus a fifth for runtime buffers, plus room for a modest context.
fn memory_needed(bytes: u64) -> u64 {
    bytes + bytes / 5 + GIB
}

fn assess(bytes: u64, needs: Option<(u32, u32, u32)>, machine: Machine) -> (Fit, String) {
    let gib = |value: u64| format!("{:.1} GB", value as f64 / 1e9);
    if let (Some(needs), Some(have)) = (needs, machine.ollama)
        && have < needs
    {
        let (a, b, c) = needs;
        return (
            Fit::NeedsNewerServer,
            format!("needs Ollama {a}.{b}.{c} or newer"),
        );
    }
    if machine
        .disk_free
        .is_some_and(|free| free < bytes + DISK_MARGIN)
    {
        return (Fit::NoDisk, "not enough free disk space".to_owned());
    }
    let needed = memory_needed(bytes);
    let Some(total) = machine.memory_total else {
        return (Fit::Unknown, "memory could not be measured".to_owned());
    };
    // Unreported video memory counts as none, never as unlimited.
    let vram = machine.vram.unwrap_or(0);
    if needed > total / 10 * 7 + vram {
        return (
            Fit::TooLarge,
            format!("needs about {} of memory", gib(needed)),
        );
    }
    let free = machine.memory_available.unwrap_or(0) + vram;
    if needed > free {
        return (
            Fit::Tight,
            format!("close other apps: needs about {}", gib(needed)),
        );
    }
    (
        Fit::Comfortable,
        format!("uses about {} of memory", gib(needed)),
    )
}

fn downloads_for(cache: &Cache, installed: &[String], machine: Machine) -> Vec<Download> {
    let mut list: Vec<Download> = BUILT_IN
        .iter()
        .filter(|entry| !installed.iter().any(|name| name == entry.name))
        .filter_map(|entry| {
            let bytes = cache.sizes.get(entry.name).copied().unwrap_or(entry.bytes);
            if bytes == 0 {
                return None;
            }
            let (fit, note) = assess(bytes, entry.needs, machine);
            Some(Download {
                name: entry.name.to_owned(),
                size_bytes: bytes,
                license: entry.license.to_owned(),
                about: entry.about.to_owned(),
                fit,
                note,
                recommended: false,
            })
        })
        .collect();
    // The largest that fits now; failing that, the smallest that fits once memory is freed.
    let best = list
        .iter()
        .rposition(|d| d.fit == Fit::Comfortable)
        .or_else(|| list.iter().position(|d| d.fit == Fit::Tight));
    if let Some(best) = best {
        list[best].recommended = true;
    }
    list
}

fn load(data_dir: &Path) -> Cache {
    // A missing or damaged cache falls back to the built-in facts.
    std::fs::read(data_dir.join(CACHE_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Offline: built-in facts, any cached refresh and a measurement of this machine.
pub(crate) fn downloads(
    data_dir: &Path,
    installed: &[String],
    ollama_version: Option<&str>,
) -> Vec<Download> {
    let machine = Machine::measure(ollama_version.and_then(version));
    downloads_for(&load(data_dir), installed, machine)
}

fn version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split(['.', '-']).map(|p| p.parse().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// Re-reads sizes from the registry. Only model names leave this machine.
pub(crate) async fn refresh(client: &Client, data_dir: &Path) -> Result<(), ModelError> {
    let mut cache = load(data_dir);
    for entry in &BUILT_IN {
        let Some((model, tag)) = entry.name.split_once(':') else {
            continue;
        };
        let url = format!("{REGISTRY}/{model}/manifests/{tag}");
        let unreachable =
            || ModelError::transient("cannot reach the model registry; showing saved information");
        let response = client
            .get(url)
            .header(
                header::ACCEPT,
                "application/vnd.docker.distribution.manifest.v2+json",
            )
            .timeout(REGISTRY_TIMEOUT)
            .send()
            .await
            .map_err(|_| unreachable())?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            cache.sizes.insert(entry.name.to_owned(), 0);
            continue;
        }
        let text = response
            .error_for_status()
            .map_err(|_| unreachable())?
            .text()
            .await
            .map_err(|_| unreachable())?;
        let size = manifest_size(&text).ok_or_else(|| {
            ModelError::Terminal("the model registry sent an unexpected reply".to_owned())
        })?;
        cache.sizes.insert(entry.name.to_owned(), size);
    }
    let bytes = serde_json::to_vec(&cache).map_err(|e| ModelError::Terminal(e.to_string()))?;
    std::fs::write(data_dir.join(CACHE_FILE), bytes)
        .map_err(|e| ModelError::Terminal(format!("cannot save the model list: {e}")))
}

fn manifest_size(text: &str) -> Option<u64> {
    let manifest: Value = serde_json::from_str(text).ok()?;
    let layers = manifest["layers"].as_array()?;
    let total: u64 = layers.iter().filter_map(|l| l["size"].as_u64()).sum();
    (total > 0).then_some(total)
}

/// Asks Ollama to fetch a listed model into its own storage. Dropping the future stops it;
/// Ollama keeps finished parts, so asking again resumes.
pub(crate) async fn pull(
    client: &Client,
    base: &str,
    name: &str,
    ollama_version: Option<&str>,
    data_dir: &Path,
    mut report: impl FnMut(PullProgress),
) -> Result<(), ModelError> {
    let wanted = downloads(data_dir, &[], ollama_version)
        .into_iter()
        .find(|d| d.name == name)
        .ok_or_else(|| {
            ModelError::Terminal(format!("`{name}` is not in Ren's list of downloads"))
        })?;
    if matches!(
        wanted.fit,
        Fit::TooLarge | Fit::NoDisk | Fit::NeedsNewerServer
    ) {
        return Err(ModelError::Terminal(format!(
            "not downloading `{name}`: {}",
            wanted.note
        )));
    }
    stream(client, &format!("{base}/api/pull"), name, &mut report).await
}

async fn stream(
    client: &Client,
    url: &str,
    name: &str,
    report: &mut impl FnMut(PullProgress),
) -> Result<(), ModelError> {
    let interrupted = || ModelError::transient("download interrupted; start it again to resume");
    let mut response = client
        .post(url)
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({ "model": name, "stream": true }).to_string())
        .send()
        .await
        .map_err(|_| ModelError::transient("cannot reach Ollama"))?;
    if !response.status().is_success() {
        return Err(ModelError::Terminal(format!(
            "Ollama refused: {}",
            response.status()
        )));
    }
    let mut layers: HashMap<String, (u64, u64)> = HashMap::new();
    let mut buffer = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| interrupted())? {
        buffer.extend_from_slice(&chunk);
        while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buffer.drain(..=end).collect();
            let update: Value = serde_json::from_slice(&line)
                .map_err(|_| ModelError::Terminal("Ollama sent an unexpected reply".to_owned()))?;
            if let Some(error) = update["error"].as_str() {
                let error: String = error.chars().take(200).collect();
                return Err(ModelError::Terminal(format!("Ollama: {error}")));
            }
            let status = update["status"].as_str().unwrap_or_default();
            if status == "success" {
                return Ok(());
            }
            if let (Some(digest), Some(total)) =
                (update["digest"].as_str(), update["total"].as_u64())
            {
                let done = update["completed"].as_u64().unwrap_or(0);
                layers.insert(digest.to_owned(), (done, total));
            }
            report(PullProgress {
                completed: layers.values().map(|l| l.0).sum(),
                total: layers.values().map(|l| l.1).sum(),
            });
        }
        if buffer.len() > MAX_LINE {
            return Err(ModelError::Terminal(
                "Ollama sent an unexpected reply".to_owned(),
            ));
        }
    }
    Err(interrupted())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn machine(total: u64, available: u64, disk: u64) -> Machine {
        Machine {
            memory_total: Some(total * GIB),
            memory_available: Some(available * GIB),
            vram: None,
            disk_free: Some(disk * GIB),
            ollama: Some((0, 33, 3)),
        }
    }

    fn recommended(list: &[Download]) -> Option<&str> {
        list.iter().find(|d| d.recommended).map(|d| d.name.as_str())
    }

    #[test]
    fn recommendations_follow_the_machine() {
        let cache = Cache::default();
        let list = downloads_for(&cache, &[], machine(15, 5, 100));
        assert_eq!(recommended(&list), Some("qwen3.5:4b"));
        let fit = |name: &str| list.iter().find(|d| d.name == name).map(|d| d.fit);
        assert_eq!(fit("qwen3.5:9b"), Some(Fit::Tight));
        assert_eq!(fit("qwen4:35b-a3b"), Some(Fit::NeedsNewerServer));

        let small = downloads_for(&cache, &[], machine(4, 1, 100));
        assert_eq!(recommended(&small), Some("qwen3.5:0.8b"));
        assert!(small.iter().any(|d| d.fit == Fit::TooLarge));
        let full = downloads_for(&cache, &[], machine(64, 60, 3));
        assert!(
            full.iter()
                .all(|d| d.fit != Fit::Comfortable || d.size_bytes < GIB * 2)
        );
        assert_eq!(
            recommended(&downloads_for(&cache, &[], machine(1, 1, 100))),
            None
        );
        let unknown = downloads_for(&cache, &[], Machine::default());
        assert!(
            unknown
                .iter()
                .all(|d| d.fit == Fit::Unknown && !d.recommended)
        );
    }

    #[test]
    fn installed_and_withdrawn_models_are_not_offered() {
        let mut cache = Cache::default();
        cache.sizes.insert("granite4.2:3b".into(), 0);
        let list = downloads_for(&cache, &["qwen3.5:4b".into()], machine(15, 12, 100));
        assert!(
            !list
                .iter()
                .any(|d| d.name == "qwen3.5:4b" || d.name == "granite4.2:3b")
        );
        assert_eq!(
            manifest_size(r#"{"layers":[{"size":3},{"size":4}]}"#),
            Some(7)
        );
        assert_eq!(manifest_size("<html>"), None);
        assert_eq!(version("0.40.21"), Some((0, 40, 21)));
        assert_eq!(version("dev"), None);
    }

    /// Serves one canned pull reply.
    fn ollama(body: &'static str) -> std::io::Result<String> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/api/pull", listener.local_addr()?);
        std::thread::spawn(move || -> std::io::Result<()> {
            let (mut stream, _) = listener.accept()?;
            let _ = stream.read(&mut [0; 2048])?;
            write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{body}")
        });
        Ok(url)
    }

    #[tokio::test]
    async fn downloads_report_progress_and_failures_honestly()
    -> Result<(), Box<dyn std::error::Error>> {
        let client = Client::new();
        let good = "{\"status\":\"pulling a\",\"digest\":\"a\",\"total\":10,\"completed\":4}\n\
                    {\"status\":\"pulling b\",\"digest\":\"b\",\"total\":10,\"completed\":10}\n\
                    {\"status\":\"success\"}\n";
        let mut seen = Vec::new();
        stream(&client, &ollama(good)?, "m", &mut |p| {
            seen.push((p.completed, p.total))
        })
        .await?;
        assert_eq!(seen, [(4, 10), (14, 20)]);
        for (body, expected) in [
            ("{\"status\":\"pulling\"}\n", "interrupted"),
            ("not json\n", "unexpected reply"),
            ("{\"error\":\"disk full\"}\n", "disk full"),
        ] {
            let error = stream(&client, &ollama(body)?, "m", &mut |_| {}).await;
            assert!(
                error.is_err_and(|e| e.to_string().contains(expected)),
                "{expected}"
            );
        }
        Ok(())
    }
}
