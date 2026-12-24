//! Read-only release discovery. No asset download, installer or Service control.
use std::time::Duration;

use reqwest::{Client, StatusCode, Url};
use semver::Version;
use serde::{Deserialize, Serialize};

const MAX_RESPONSE: usize = 2 * 1024 * 1024;
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy)]
#[allow(dead_code)] // The composition entry selects one variant per target; tests exercise all.
pub(crate) enum ReleasePlatform {
    Mac,
    Windows,
    Unsupported,
}

pub(crate) struct ReleaseUpdates {
    repository: Option<Repository>,
    platform: ReleasePlatform,
    checking: tokio::sync::Mutex<()>,
}

impl ReleaseUpdates {
    pub(crate) fn new(platform: ReleasePlatform) -> Self {
        Self {
            repository: option_env!("VIBE_UPDATE_REPOSITORY").and_then(Repository::parse),
            platform,
            checking: tokio::sync::Mutex::new(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Repository(String);

impl Repository {
    fn parse(value: &str) -> Option<Self> {
        let value = value
            .trim()
            .strip_prefix("https://github.com/")
            .unwrap_or(value.trim());
        let value = value
            .trim_end_matches('/')
            .strip_suffix(".git")
            .unwrap_or(value.trim_end_matches('/'));
        let (owner, repo) = value.split_once('/')?;
        if owner.is_empty()
            || repo.is_empty()
            || matches!(repo, "." | "..")
            || value.len() > 200
            || !owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return None;
        }
        Some(Self(value.to_owned()))
    }

    fn releases_url(&self) -> String {
        format!("https://github.com/{}/releases", self.0)
    }

    fn tag_url(&self, tag: &str) -> Result<String, String> {
        parse_tag(tag).ok_or("invalid_tag")?;
        let mut url = Url::parse(&self.releases_url()).map_err(|_| "invalid_tag")?;
        url.path_segments_mut()
            .map_err(|()| "invalid_tag")?
            .push("tag")
            .push(tag);
        Ok(url.to_string())
    }

    fn asset_matches(&self, tag: &str, asset: &Asset, platform: ReleasePlatform) -> bool {
        let extension = std::path::Path::new(&asset.name).extension();
        let suffix = extension.is_some_and(|ext| match platform {
            ReleasePlatform::Mac => ext.eq_ignore_ascii_case("dmg"),
            ReleasePlatform::Windows => {
                ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("msi")
            }
            ReleasePlatform::Unsupported => false,
        });
        if !suffix || asset.state != "uploaded" || asset.size == 0 {
            return false;
        }
        let Ok(mut expected) = Url::parse(&self.releases_url()) else {
            return false;
        };
        let Ok(mut segments) = expected.path_segments_mut() else {
            return false;
        };
        segments.push("download").push(tag).push(&asset.name);
        drop(segments);
        expected.as_str() == asset.browser_download_url
    }
}

fn parse_tag(tag: &str) -> Option<Version> {
    if tag.len() > 128 {
        return None;
    }
    Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateInfo {
    current_version: &'static str,
    repository: Option<String>,
    releases_url: Option<String>,
    automatic_checks: bool,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    state: String,
    size: u64,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AvailableRelease {
    version: String,
    tag: String,
    notes: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateCheck {
    status: &'static str,
    release: Option<AvailableRelease>,
}

fn select_release(
    bytes: &[u8],
    repo: &Repository,
    platform: ReleasePlatform,
    current: &str,
) -> Result<UpdateCheck, String> {
    let current = Version::parse(current).map_err(|_| "invalid_response")?;
    let releases: Vec<GitHubRelease> =
        serde_json::from_slice(bytes).map_err(|_| "invalid_response")?;
    let latest = releases
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| {
            let version = parse_tag(&r.tag_name)?;
            r.assets
                .iter()
                .any(|a| repo.asset_matches(&r.tag_name, a, platform))
                .then_some((version, r))
        })
        .max_by(|(a, _), (b, _)| a.cmp_precedence(b));
    let Some((version, release)) = latest else {
        return Ok(UpdateCheck {
            status: "no_release",
            release: None,
        });
    };
    if !version.cmp_precedence(&current).is_gt() {
        return Ok(UpdateCheck {
            status: "up_to_date",
            release: None,
        });
    }
    Ok(UpdateCheck {
        status: "available",
        release: Some(AvailableRelease {
            version: version.to_string(),
            tag: release.tag_name,
            notes: release
                .body
                .unwrap_or_default()
                .chars()
                .take(4000)
                .collect(),
        }),
    })
}

async fn read_response(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    match response.status() {
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => return Err("rate_limited".into()),
        status if !status.is_success() => return Err("unavailable".into()),
        _ => {}
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_RESPONSE as u64)
        || response
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|n| n.to_str().ok()?.parse::<u64>().ok())
            .is_some_and(|n| n > MAX_RESPONSE as u64)
    {
        return Err("invalid_response".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "network")? {
        if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE {
            return Err("invalid_response".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn main_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err("forbidden".into())
    }
}

#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauri injects owned window/state command arguments.
pub(crate) fn release_update_info(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, ReleaseUpdates>,
) -> Result<UpdateInfo, String> {
    main_window(&window)?;
    Ok(UpdateInfo {
        current_version: CURRENT_VERSION,
        repository: state.repository.as_ref().map(|repo| repo.0.clone()),
        releases_url: state.repository.as_ref().map(Repository::releases_url),
        automatic_checks: !cfg!(debug_assertions),
    })
}

#[tauri::command]
pub(crate) async fn release_update_check(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, ReleaseUpdates>,
) -> Result<UpdateCheck, String> {
    main_window(&window)?;
    let repo = state.repository.as_ref().ok_or("not_configured")?;
    let _guard = state.checking.try_lock().map_err(|_| "busy")?;
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("Vibe-Keeper/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| "network")?;
    let response = client
        .get(format!(
            "https://api.github.com/repos/{}/releases?per_page=100",
            repo.0
        ))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|_| "network")?;
    let bytes = read_response(response).await?;
    select_release(&bytes, repo, state.platform, CURRENT_VERSION)
}

#[tauri::command]
pub(crate) async fn release_update_open(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, ReleaseUpdates>,
    tag: Option<String>,
) -> Result<(), String> {
    main_window(&window)?;
    let repo = state.repository.as_ref().ok_or("not_configured")?;
    let url = tag.map_or_else(|| Ok(repo.releases_url()), |tag| repo.tag_url(&tag))?;
    vibe_platform::open_browser_url(&url)
        .await
        .map_err(|_| "open_failed".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn repo() -> Repository {
        Repository::parse("example/vibe-keeper").unwrap()
    }
    fn release(tag: &str, asset: &str) -> serde_json::Value {
        json!({"tag_name": tag, "body": "Release notes", "draft": false,
            "assets": [{"name": asset, "state": "uploaded", "size": 128,
                "browser_download_url": format!("https://github.com/example/vibe-keeper/releases/download/{tag}/{asset}")}]})
    }
    fn select(
        releases: &serde_json::Value,
        platform: ReleasePlatform,
        current: &str,
    ) -> UpdateCheck {
        select_release(
            &serde_json::to_vec(releases).unwrap(),
            &repo(),
            platform,
            current,
        )
        .unwrap()
    }

    #[test]
    fn repository_and_open_targets_cannot_escape_the_configured_github_project() {
        assert_eq!(
            Repository::parse(" https://github.com/example/vibe-keeper.git/ "),
            Some(repo())
        );
        for invalid in [
            "",
            "https://evil.test/example/repo",
            "example/repo/releases",
            "example/repo?token=x",
            "example/..",
            "a@github.com/repo",
        ] {
            assert!(Repository::parse(invalid).is_none(), "{invalid}");
        }
        assert!(repo().tag_url("https://evil.test").is_err());
        assert!(repo().tag_url("../releases").is_err());
        assert_eq!(
            repo().tag_url("v0.1.1-preview.1").unwrap(),
            "https://github.com/example/vibe-keeper/releases/tag/v0.1.1-preview.1"
        );
    }

    #[test]
    fn previews_are_compared_by_semver_instead_of_api_order_or_text() {
        let result = select(
            &json!([
                release("v0.1.1-preview.2", "mac.dmg"),
                release("v0.1.1-preview.10", "mac.dmg"),
                release("v0.1.0", "mac.dmg")
            ]),
            ReleasePlatform::Mac,
            "0.1.0",
        );
        assert_eq!(result.status, "available");
        assert_eq!(result.release.unwrap().version, "0.1.1-preview.10");
        assert_eq!(
            select(
                &json!([release("v0.1.1", "mac.dmg")]),
                ReleasePlatform::Mac,
                "0.1.1-preview.10"
            )
            .status,
            "available"
        );
        assert_eq!(
            select(
                &json!([release("v0.1.0-preview.1", "mac.dmg")]),
                ReleasePlatform::Mac,
                "0.1.0"
            )
            .status,
            "up_to_date"
        );
        assert_eq!(
            select(
                &json!([release("v0.1.0+new", "mac.dmg")]),
                ReleasePlatform::Mac,
                "0.1.0+old"
            )
            .status,
            "up_to_date"
        );
    }

    #[test]
    fn wrong_platform_drafts_external_and_empty_assets_are_not_offered() {
        let mut draft = release("v9.0.0", "mac.dmg");
        draft["draft"] = json!(true);
        let mut external = release("v8.0.0", "mac.dmg");
        external["assets"][0]["browser_download_url"] = json!("https://evil.test/mac.dmg");
        let mut empty = release("v7.0.0", "mac.dmg");
        empty["assets"][0]["size"] = json!(0);
        let releases = json!([
            draft,
            external,
            empty,
            release("v6.0.0", "win.exe"),
            release("updater", "mac.dmg"),
            release("v0.2.0", "mac.dmg")
        ]);
        assert_eq!(
            select(&releases, ReleasePlatform::Mac, "0.1.0")
                .release
                .unwrap()
                .version,
            "0.2.0"
        );
        assert_eq!(
            select(&releases, ReleasePlatform::Windows, "0.1.0")
                .release
                .unwrap()
                .version,
            "6.0.0"
        );
        assert_eq!(
            select(&releases, ReleasePlatform::Unsupported, "0.1.0").status,
            "no_release"
        );
    }

    #[test]
    fn no_release_is_distinct_from_up_to_date_and_notes_are_bounded() {
        assert_eq!(
            select(&json!([]), ReleasePlatform::Mac, "0.1.0").status,
            "no_release"
        );
        assert!(select_release(b"{}", &repo(), ReleasePlatform::Mac, "0.1.0").is_err());
        let mut latest = release("v0.2.0", "mac.dmg");
        latest["body"] = json!("文".repeat(5000));
        assert_eq!(
            select(&json!([latest]), ReleasePlatform::Mac, "0.1.0")
                .release
                .unwrap()
                .notes
                .chars()
                .count(),
            4000
        );
    }

    #[tokio::test]
    async fn http_errors_and_oversized_content_never_become_up_to_date() {
        for (status, expected) in [
            (403, "rate_limited"),
            (429, "rate_limited"),
            (404, "unavailable"),
            (500, "unavailable"),
        ] {
            let response = reqwest::Response::from(
                http::Response::builder().status(status).body("[]").unwrap(),
            );
            assert_eq!(read_response(response).await.unwrap_err(), expected);
        }
        let response = reqwest::Response::from(
            http::Response::builder()
                .header("content-length", MAX_RESPONSE + 1)
                .body("[]")
                .unwrap(),
        );
        assert_eq!(
            read_response(response).await.unwrap_err(),
            "invalid_response"
        );
        let response = reqwest::Response::from(http::Response::new(vec![b' '; MAX_RESPONSE + 1]));
        assert_eq!(
            read_response(response).await.unwrap_err(),
            "invalid_response"
        );
    }
}
