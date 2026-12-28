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

pub(super) fn watch(cx: &mut Context<ApplicationView>) {
    let Some(current) = option_env!("ANARLOG_BUILD_NUMBER").and_then(|n| n.parse::<u64>().ok())
    else {
        return;
    };
    cx.spawn(async move |_, cx| {
        cx.background_executor().timer(FIRST_CHECK).await;
        let mut announced = current;
        loop {
            if let Some((build, url)) = cx.background_spawn(async { latest_release() }).await
                && build > announced
            {
                announced = build;
                cx.update(|cx| {
                    toasts::show(
                        toasts::Toast::info(format!("Nova versão disponível (build {build})"))
                            .id(TOAST_ID)
                            .sticky()
                            .action("Baixar", move |_, cx| cx.open_url(&url)),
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
fn latest_release() -> Option<(u64, String)> {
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

fn parse_latest(json: &[u8]) -> Option<(u64, String)> {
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
            Some((build, release["html_url"].as_str()?.to_owned()))
        })
        .max_by_key(|(build, _)| *build)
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
        assert_eq!(parse_latest(json), Some((10, "u10".to_string())));
        assert_eq!(parse_latest(b"not json"), None);
    }
}
