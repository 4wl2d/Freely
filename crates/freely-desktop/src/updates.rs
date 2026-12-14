use anyhow::{ensure, Context};
use reqwest::{header, StatusCode};
use semver::Version;
use serde::Deserialize;
use std::time::Duration;

const LATEST_RELEASE_API: &str = "https://api.github.com/repos/4wl2d/Freely/releases/latest";
pub const RELEASES_URL: &str = "https://github.com/4wl2d/Freely/releases/latest";

#[derive(Debug, PartialEq, Eq)]
pub enum UpdateStatus {
    Current,
    Available(String),
    Unpublished,
}

pub type UpdateCheckError = anyhow::Error;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

pub async fn check() -> Result<UpdateStatus, UpdateCheckError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let response = client
        .get(LATEST_RELEASE_API)
        .header(header::ACCEPT, "application/vnd.github+json")
        .header(header::USER_AGENT, "Freely")
        .header("X-GitHub-Api-Version", "2026-03-10")
        .send()
        .await?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(UpdateStatus::Unpublished);
    }
    ensure!(
        response.status() == StatusCode::OK,
        "GitHub release metadata returned HTTP {}",
        response.status()
    );
    let release = response.json::<Release>().await?;
    status_for_tag(env!("CARGO_PKG_VERSION"), release.tag_name)
}

fn status_for_tag(installed: &str, tag: String) -> Result<UpdateStatus, UpdateCheckError> {
    let installed = Version::parse(installed).context("Invalid Freely package version")?;
    let published = Version::parse(tag.strip_prefix('v').unwrap_or(&tag))
        .context("Invalid stable Freely release version")?;
    ensure!(published.pre.is_empty(), "Expected a stable Freely release");
    if published.cmp_precedence(&installed).is_gt() {
        Ok(UpdateStatus::Available(tag))
    } else {
        Ok(UpdateStatus::Current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_stable_versions_numerically_and_preserves_the_release_tag() {
        assert_eq!(
            status_for_tag("1.9.12", "v1.10.0".into()).unwrap(),
            UpdateStatus::Available("v1.10.0".into())
        );
        assert_eq!(
            status_for_tag("1.0.1", "v1.0.0".into()).unwrap(),
            UpdateStatus::Current
        );
    }

    #[test]
    fn build_metadata_does_not_make_the_same_version_newer() {
        assert_eq!(
            status_for_tag("1.0.0", "v1.0.0+release".into()).unwrap(),
            UpdateStatus::Current
        );
    }

    #[test]
    fn rejects_non_versions_and_prereleases() {
        assert!(status_for_tag("1.0.0", "latest".into()).is_err());
        assert!(status_for_tag("1.0.0", "v1.1.0-rc.1".into()).is_err());
    }
}
