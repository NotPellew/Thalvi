//! What kind of build this binary is, fixed at compile time by `THALVI_BUILD`: a stable release,
//! a development build, or a test build of a pull request that is visibly marked and never updates
//! itself or rewrites the app menu or login entry.

use semver::Version;

/// The repository, for the links that name a pull request.
pub const REPO: &str = "https://github.com/NotPellew/Thalvi";

/// What kind of build this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildKind {
    /// A stable release.
    Release,
    /// A development build, `X.Y.Z-dev.N`.
    Development,
    /// A test build of a pull request.
    Test(TestBuild),
}

impl BuildKind {
    /// The test build this is, when it is one.
    #[must_use]
    pub fn test(self) -> Option<TestBuild> {
        match self {
            Self::Test(test) => Some(test),
            Self::Release | Self::Development => None,
        }
    }
}

/// A test build of pull request `pr` at commit `commit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TestBuild {
    pub pr: u32,
    pub commit: &'static str,
}

impl TestBuild {
    /// `Test build · PR #1020 · a4c7246`: the tray and everywhere else that says which build runs.
    #[must_use]
    pub fn badge(&self) -> String {
        format!("Test build · PR #{} · {}", self.pr, self.commit)
    }

    /// Why a test build never updates itself, which "Check for updates" shows.
    #[must_use]
    pub fn unsupported_reason(&self) -> String {
        format!("Test build of PR #{}. It doesn't update itself.", self.pr)
    }

    /// The pull request's page.
    #[must_use]
    pub fn pr_url(&self) -> String {
        format!("{REPO}/pull/{}", self.pr)
    }
}

/// The test build this binary is, when compiled with `THALVI_BUILD=pr:N:commit`. The build script refuses any other
/// value.
#[must_use]
pub fn test_build() -> Option<TestBuild> {
    option_env!("THALVI_BUILD").and_then(stamped)
}

fn stamped(stamp: &'static str) -> Option<TestBuild> {
    let (pr, commit) = stamp.strip_prefix("pr:")?.split_once(':')?;
    Some(TestBuild {
        pr: pr.parse().ok()?,
        commit,
    })
}

/// The kind of this build: a test build when compiled with `THALVI_BUILD=pr:N:commit`; otherwise a
/// stable release or a development build, told apart by the version's pre-release tag.
#[must_use]
pub fn kind(version: &Version) -> BuildKind {
    match test_build() {
        Some(test) => BuildKind::Test(test),
        None => {
            if version.pre.is_empty() {
                BuildKind::Release
            } else {
                BuildKind::Development
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn a_normal_build_is_a_release_or_development_by_its_version() {
        assert_eq!(kind(&version("0.1.5")), BuildKind::Release);
        assert_eq!(kind(&version("0.1.6-dev.225")), BuildKind::Development);
        assert_eq!(BuildKind::Release.test(), None);
    }

    #[test]
    fn a_test_build_names_its_pull_request_and_commit() {
        let test = stamped("pr:1020:a4c7246").unwrap();
        assert_eq!(test.badge(), "Test build · PR #1020 · a4c7246");
        assert_eq!(
            test.unsupported_reason(),
            "Test build of PR #1020. It doesn't update itself."
        );
        assert_eq!(
            test.pr_url(),
            "https://github.com/NotPellew/Thalvi/pull/1020"
        );
        assert_eq!(BuildKind::Test(test).test(), Some(test));
    }
}
