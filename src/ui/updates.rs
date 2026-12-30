use crate::install::{Asset, Staged};
use reqwest::{blocking::Client, redirect::Policy, StatusCode};
use serde_json::Value;
use std::{
    io::Read,
    sync::mpsc::{channel, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LATEST: &str = "https://api.github.com/repos/t9foon1337/PulseIsland/releases/latest";
const INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY: Duration = Duration::from_secs(5 * 60);
const COOLDOWN: Duration = Duration::from_secs(5);
const MAX_BYTES: u64 = 256 * 1024;

type Version = [u64; 3];

enum Release {
    Current,
    Newer(Version, Asset),
}

// A failure carries the minimum delay before a manual retry.
type Check = Result<Release, Duration>;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) enum Status {
    #[default]
    Idle,
    Checking,
    Current,
    Failed,
    Available(String),
    Downloading,
    InstallFailed(&'static str),
    Restarting,
}

impl Status {
    pub(super) fn busy(&self) -> bool {
        matches!(self, Self::Checking | Self::Downloading | Self::Restarting)
    }
}

#[derive(Default)]
pub(super) struct Updates {
    status: Status,
    next: Option<Instant>,
    retry_at: Option<Instant>,
    pending: Option<Receiver<Check>>,
    notified: Option<Version>,
    asset: Option<Asset>,
    download: Option<Receiver<Result<Staged, &'static str>>>,
}

impl Updates {
    pub(super) fn start(&mut self) {
        if self.next.is_none() {
            self.next = Some(Instant::now());
            self.check();
        }
    }

    pub(super) fn status(&self) -> &Status {
        &self.status
    }

    pub(super) fn has_offer(&self) -> bool {
        self.asset.is_some()
    }

    pub(super) fn confirm_update(&mut self) {
        let Some(asset) = self.asset.as_ref().filter(|_| !self.status.busy()) else {
            return;
        };
        if !crate::install::confirm(&asset.tag) {
            return;
        }
        // A scheduled refresh must not change the release just approved.
        self.pending = None;
        self.next = Some(Instant::now() + INTERVAL);
        let asset = asset.clone();
        let (tx, rx) = channel();
        self.download = Some(rx);
        self.status = Status::Downloading;
        let _ = thread::Builder::new().spawn(move || {
            let _ = tx.send(asset.download());
        });
    }

    pub(super) fn check(&mut self) {
        if self.next.is_none()
            || self.pending.is_some()
            || self.download.is_some()
            || self.retry_at.is_some_and(|at| Instant::now() < at)
        {
            return;
        }
        if self.asset.is_none() {
            self.status = Status::Checking;
        }
        let (tx, rx) = channel();
        self.pending = Some(rx);
        // A failed spawn also disconnects the channel, handled in tick.
        let _ = thread::Builder::new().spawn(move || {
            let _ = tx.send(fetch());
        });
    }

    pub(super) fn tick(&mut self) -> Option<String> {
        if let Some(rx) = &self.download {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => Err("Загрузка прервалась. Попробуйте ещё раз"),
            };
            self.download = None;
            self.status = match result.and_then(Staged::restart) {
                Ok(()) => Status::Restarting,
                Err(message) => Status::InstallFailed(message),
            };
            return None;
        }
        let Some(rx) = &self.pending else {
            if self.next.is_some_and(|at| Instant::now() >= at) {
                self.check();
            }
            return None;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(COOLDOWN),
        };
        self.pending = None;
        let now = Instant::now();
        self.next = Some(now + INTERVAL);
        match result {
            Ok(Release::Current) => {
                self.status = Status::Current;
                self.asset = None;
            }
            Ok(Release::Newer(version, asset)) => {
                let [major, minor, patch] = version;
                let text = format!("{major}.{minor}.{patch}");
                self.asset = Some(asset);
                let alert = (Some(version) > self.notified).then(|| text.clone());
                self.notified = self.notified.max(Some(version));
                self.status = Status::Available(text);
                return alert;
            }
            Err(delay) => {
                self.retry_at = Some(now + delay);
                self.next = Some(now + RETRY.max(delay));
                if self.asset.is_none() {
                    self.status = Status::Failed;
                }
            }
        }
        None
    }
}

fn fetch() -> Check {
    let response = Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .user_agent(concat!("PulseIsland/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(10))
        .build()
        .and_then(|client| client.get(LATEST).send())
        .map_err(|_| COOLDOWN)?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
            let seconds = |name: &str| {
                response
                    .headers()
                    .get(name)?
                    .to_str()
                    .ok()?
                    .parse::<u64>()
                    .ok()
            };
            let wait = seconds("retry-after").or_else(|| {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
                Some(seconds("x-ratelimit-reset")?.saturating_sub(now.as_secs()))
            });
            return Err(Duration::from_secs(wait.unwrap_or(60).clamp(60, 3600)));
        }
        _ => return Err(COOLDOWN),
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| COOLDOWN)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(COOLDOWN);
    }
    let release = serde_json::from_slice(&bytes).map_err(|_| COOLDOWN)?;
    parse_release(&release, env!("CARGO_PKG_VERSION")).ok_or(COOLDOWN)
}

fn version(text: &str) -> Option<Version> {
    let mut parts = text.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next()?;
        if (part.len() > 1 && part.starts_with('0')) || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

fn parse_release(release: &Value, installed: &str) -> Option<Release> {
    if release["draft"] != false || release["prerelease"] != false {
        return None;
    }
    let tag = release["tag_name"].as_str()?;
    let latest = version(tag.strip_prefix('v').unwrap_or(tag))?;
    if latest <= version(installed)? {
        return Some(Release::Current);
    }
    let url = format!(
        "https://github.com/t9foon1337/PulseIsland/releases/download/{tag}/PulseIsland.exe"
    );
    let asset = release["assets"].as_array()?.iter().find(|asset| {
        asset["name"] == "PulseIsland.exe"
            && asset["state"] == "uploaded"
            && asset["browser_download_url"] == url
    })?;
    let size = asset["size"].as_u64()?;
    let digest = asset["digest"].as_str()?.strip_prefix("sha256:")?;
    let file = Asset::new(tag, url, size, digest)?;
    Some(Release::Newer(latest, file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const URL: &str =
        "https://github.com/t9foon1337/PulseIsland/releases/download/v1.10.0/PulseIsland.exe";
    const HASH: &str = "15b47c27d5d5bee7163ef1827329e877fb6a3c1203913451936a002f8ed65e21";

    #[test]
    fn comparison_is_numeric_and_rejects_non_stable_tags() {
        let mut release = json!({"draft": false, "prerelease": false, "tag_name": "v1.10.0"});
        for installed in ["1.10.0", "2.0.0"] {
            assert!(matches!(
                parse_release(&release, installed),
                Some(Release::Current)
            ));
        }
        for tag in [
            "1.2",
            "1.2.3.4",
            "v1.2.3-rc1",
            "1.02.3",
            "1.+2.3",
            "v1.2.3/path",
        ] {
            release["tag_name"] = json!(tag);
            assert!(parse_release(&release, "2.0.0").is_none(), "{tag}");
        }
    }

    #[test]
    fn only_a_published_executable_for_the_exact_tag_is_offered() {
        let release = json!({
            "tag_name": "v1.10.0", "draft": false, "prerelease": false,
            "assets": [{"name": "PulseIsland.exe", "state": "uploaded", "size": 42,
                        "digest": format!("sha256:{HASH}"), "browser_download_url": URL}]
        });
        assert!(
            matches!(parse_release(&release, "1.9.9"), Some(Release::Newer([1, 10, 0], asset)) if asset.tag == "v1.10.0")
        );
        for flag in ["draft", "prerelease"] {
            let mut invalid = release.clone();
            invalid[flag] = json!(true);
            assert!(parse_release(&invalid, "1.9.9").is_none());
        }
        for (field, value) in [
            ("name", json!("other.exe")),
            ("size", json!(0)),
            ("size", json!(100_000_000)),
            ("digest", Value::Null),
            ("digest", json!("sha256:0123")),
            ("digest", json!(format!("md5:{HASH}"))),
            ("state", json!("starter")),
            (
                "browser_download_url",
                json!(URL.replace("v1.10.0", "v1.9.0")),
            ),
        ] {
            let mut invalid = release.clone();
            invalid["assets"][0][field] = value;
            assert!(parse_release(&invalid, "1.9.9").is_none());
        }
    }

    #[test]
    fn a_failed_refresh_preserves_the_offer_without_repeating_the_alert() {
        let mut updates = Updates::default();
        let report = |updates: &mut Updates, result| {
            let (tx, rx) = channel();
            updates.pending = Some(rx);
            tx.send(result).unwrap();
            updates.tick()
        };
        let offer = || {
            Ok(Release::Newer(
                [1, 10, 0],
                Asset::new("v1.10.0", URL.into(), 42, HASH).unwrap(),
            ))
        };
        assert_eq!(report(&mut updates, offer()).as_deref(), Some("1.10.0"));
        assert_eq!(report(&mut updates, Err(COOLDOWN)), None);
        assert_eq!(updates.status(), &Status::Available("1.10.0".into()));
        assert!(updates.has_offer());
        assert_eq!(report(&mut updates, offer()), None);
        assert_eq!(report(&mut updates, Ok(Release::Current)), None);
        assert!(!updates.has_offer());
        assert_eq!(report(&mut updates, Err(COOLDOWN)), None);
        assert_eq!(updates.status(), &Status::Failed);
    }
}
