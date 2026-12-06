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

/// The compile-time stamp `THALVI_BUILD` gives: `pr:<N>:<commit>` marks a test build; unset means a
/// normal build whose kind the version's pre-release tag tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stamp {
    Normal,
    Test(TestBuild),
}

impl Stamp {
    fn parse(text: Option<&'static str>) -> Self {
        let Some((pr, commit)) = text.and_then(|text| {
            text.strip_prefix("pr:")
                .and_then(|rest| rest.split_once(':'))
        }) else {
            return Self::Normal;
        };
        let mut number = 0_u64;
        for byte in pr.bytes() {
            if !byte.is_ascii_digit() {
                return Self::Normal;
            }
            number = number * 10 + u64::from(byte - b'0');
        }
        let Ok(pr) = u32::try_from(number) else {
            return Self::Normal;
        };
        if pr == 0
            || !(7..=40).contains(&commit.len())
            || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Self::Normal;
        }
        Self::Test(TestBuild { pr, commit })
    }
}

/// The compile-time stamp, parsed once; `option_env!` reads `THALVI_BUILD` at compile time.
fn stamp() -> Stamp {
    static STAMP: std::sync::OnceLock<Stamp> = std::sync::OnceLock::new();
    *STAMP.get_or_init(|| Stamp::parse(option_env!("THALVI_BUILD")))
}

/// The test build this binary is, when compiled with `THALVI_BUILD=pr:N:commit`.
#[must_use]
pub fn test_build() -> Option<TestBuild> {
    match stamp() {
        Stamp::Test(test) => Some(test),
        Stamp::Normal => None,
    }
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
    fn the_stamp_parses_a_test_build_and_refuses_anything_else() {
        for not_a_stamp in [
            None,
            Some(""),
            Some("release"),
            Some("pr"),
            Some("pr:"),
            Some("pr:1020"),
            Some("pr:1020:"),
            Some("pr:abc:a4c7246"),
            Some("pr:1020:a4c7"),
            Some("pr:1020:not-hex!"),
            Some("pr:1020:a4c7246 extra"),
        ] {
            assert_eq!(Stamp::parse(not_a_stamp), Stamp::Normal, "{not_a_stamp:?}");
        }
        assert_eq!(
            Stamp::parse(Some("pr:1020:a4c7246")),
            Stamp::Test(TestBuild {
                pr: 1020,
                commit: "a4c7246"
            })
        );
        assert_eq!(
            Stamp::parse(Some("pr:7:0123456789abcdef0123456789abcdef01234567")),
            Stamp::Test(TestBuild {
                pr: 7,
                commit: "0123456789abcdef0123456789abcdef01234567"
            })
        );
    }

    #[test]
    fn a_normal_build_is_a_release_or_development_by_its_version() {
        assert_eq!(kind(&version("0.1.5")), BuildKind::Release);
        assert_eq!(kind(&version("0.1.6-dev.225")), BuildKind::Development);
        assert_eq!(BuildKind::Release.test(), None);
    }

    #[test]
    fn a_test_build_names_its_pull_request_and_commit() {
        let test = TestBuild {
            pr: 1020,
            commit: "a4c7246",
        };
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
