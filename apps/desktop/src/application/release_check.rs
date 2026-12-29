//! Tells the user when a newer GitHub release of this fork exists (local patch).
//!
//! CI bakes its run number into the binary (`ANARLOG_BUILD_NUMBER`) and publishes the matching
//! `build-<run number>` release, so "newer" is just a bigger number. Local builds have no number
//! and never check.

use std::{process::Command, time::Duration};

use gpui::{AppContext as _, Context};

use super::{ApplicationView, toasts};

const RELEASES_API: &str =
    "https://api.github.com/repos/DevTungs/anarlog-netrix/releases?per_page=10";
const FIRST_CHECK: Duration = Duration::from_secs(30);
const INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const TOAST_ID: &str = "release-update-available";
const DOWNLOAD_PREFIX: &str = "https://github.com/DevTungs/anarlog-netrix/releases/download/";

struct Release {
    build: u64,
    url: String,
    assets: Vec<Asset>,
}

struct Asset {
    name: String,
    url: String,
    sha256: String,
}

pub(super) fn watch(cx: &mut Context<ApplicationView>) {
    let Some(current) = option_env!("ANARLOG_BUILD_NUMBER").and_then(|n| n.parse::<u64>().ok())
    else {
        return;
    };
    cx.spawn(async move |_, cx| {
        cx.background_executor().timer(FIRST_CHECK).await;
        let mut announced = current;
        loop {
            if let Some(release) = cx.background_spawn(async { latest_release() }).await
                && release.build > announced
            {
                announced = release.build;
                let release = std::sync::Arc::new(release);
                cx.update(|cx| {
                    toasts::show(
                        toasts::Toast::info(format!(
                            "Nova versão disponível (build {})",
                            release.build
                        ))
                        .id(TOAST_ID)
                        .sticky()
                        .action("Instalar do GitHub", move |_, cx| install(release.clone(), cx)),
                        cx,
                    );
                });
            }
            cx.background_executor().timer(INTERVAL).await;
        }
    })
    .detach();
}

// shortcut: shells out to curl so no HTTP runtime is needed here; switch to reqwest if curl can be missing.
fn latest_release() -> Option<Release> {
    let output = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "20",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: anarlog-netrix",
            RELEASES_API,
        ])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| parse_latest(&output.stdout))
        .flatten()
}

fn parse_latest(json: &[u8]) -> Option<Release> {
    let releases: serde_json::Value = serde_json::from_slice(json).ok()?;
    releases
        .as_array()?
        .iter()
        .filter(|release| release["draft"] != true)
        .filter_map(|release| {
            let build = release["tag_name"]
                .as_str()?
                .strip_prefix("build-")?
                .parse::<u64>()
                .ok()?;
            let assets = release["assets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|asset| {
                    Some(Asset {
                        name: asset["name"].as_str()?.to_owned(),
                        url: asset["browser_download_url"].as_str()?.to_owned(),
                        sha256: asset["digest"].as_str()?.strip_prefix("sha256:")?.to_owned(),
                    })
                })
                .collect();
            Some(Release {
                build,
                url: release["html_url"].as_str()?.to_owned(),
                assets,
            })
        })
        .max_by_key(|release| release.build)
}

/// Downloads the package for this distro, checks the SHA-256 GitHub publishes for it and installs
/// it through polkit. Runs only after the user clicks the toast button.
// shortcut: the SHA-256 only catches corruption, not a compromised GitHub account; upgrade to a
// signed release (own minisign key) before trusting this beyond a personal setup.
fn install(release: std::sync::Arc<Release>, cx: &mut gpui::App) {
    toasts::show(
        toasts::Toast::info("Baixando atualização…").id(TOAST_ID).sticky(),
        cx,
    );
    cx.spawn(async move |cx| {
        let page = release.url.clone();
        let result = cx
            .background_spawn(async move { download_and_install(&release) })
            .await;
        cx.update(|cx| match result {
            Ok(()) => toasts::show(
                toasts::Toast::success("Atualização instalada. Reabra o Anarlog.")
                    .id(TOAST_ID)
                    .sticky(),
                cx,
            ),
            Err(error) => toasts::show(
                toasts::Toast::error(format!("Falha ao atualizar: {error}"))
                    .id(TOAST_ID)
                    .sticky()
                    .action("Abrir página", move |_, cx| cx.open_url(&page)),
                cx,
            ),
        });
    })
    .detach();
}

fn download_and_install(release: &Release) -> Result<(), String> {
    let (suffix, command): (&str, &[&str]) = if which("pacman") {
        (".pkg.tar.zst", &["pacman", "-U", "--noconfirm"])
    } else if which("dnf") {
        (".rpm", &["dnf", "install", "-y"])
    } else {
        return Err("sem pacman ou dnf neste sistema".into());
    };
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name.ends_with(suffix))
        .ok_or("a release não tem pacote para esta distro")?;
    if !asset.url.starts_with(DOWNLOAD_PREFIX)
        || asset.name.contains('/')
        || asset.sha256.len() != 64
        || !asset.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("origem ou checksum do pacote inválidos".into());
    }
    let dir = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .ok_or("HOME indefinido")?
        .join(".cache/anarlog/updates")
        .join(release.build.to_string());
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(&asset.name);
    run(Command::new("curl").args(["-fsSL", "--proto", "=https", "-o"]).arg(&file).arg(&asset.url))
        .map_err(|e| format!("download: {e}"))?;
    let sum = Command::new("sha256sum").arg(&file).output().map_err(|e| e.to_string())?;
    let actual = String::from_utf8_lossy(&sum.stdout);
    if actual.split_whitespace().next() != Some(&asset.sha256.to_lowercase()) {
        let _ = std::fs::remove_file(&file);
        return Err("checksum não confere, pacote descartado".into());
    }
    run(Command::new("pkexec").args(command).arg(&file))
        .map_err(|e| format!("instalação cancelada ou falhou ({e})"))
}

fn run(command: &mut Command) -> Result<(), String> {
    let status = command.status().map_err(|e| e.to_string())?;
    status.success().then_some(()).ok_or_else(|| status.to_string())
}

fn which(program: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {program}")])
        .output()
        .is_ok_and(|output| output.status.success())
}

#[cfg(test)]
mod tests {
    use super::parse_latest;

    #[test]
    fn picks_the_highest_build_and_skips_drafts_and_other_tags() {
        let json = br#"[
            {"tag_name":"build-9","html_url":"u9","draft":false},
            {"tag_name":"build-12","html_url":"u12","draft":true},
            {"tag_name":"v2.0.22","html_url":"uv","draft":false},
            {"tag_name":"build-10","html_url":"u10","draft":false}
        ]"#;
        let latest = parse_latest(json).unwrap();
        assert_eq!((latest.build, latest.url.as_str()), (10, "u10"));
        assert!(parse_latest(b"not json").is_none());
    }

    #[test]
    fn reads_package_assets_with_their_sha256() {
        let json = br#"[{"tag_name":"build-3","html_url":"u","draft":false,"assets":[
            {"name":"a.rpm","browser_download_url":"d","digest":"sha256:ab"},
            {"name":"nodigest.rpm","browser_download_url":"d2"}]}]"#;
        let assets = parse_latest(json).unwrap().assets;
        assert_eq!(assets.len(), 1);
        assert_eq!((assets[0].name.as_str(), assets[0].sha256.as_str()), ("a.rpm", "ab"));
    }
}
