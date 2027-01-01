fn main() {
    println!("cargo:rerun-if-env-changed=THALVI_RELEASE_BUILD");
    println!("cargo:rerun-if-env-changed=THALVI_BUILD");
    assert!(
        !cfg!(feature = "update-fixture") || std::env::var_os("THALVI_RELEASE_BUILD").is_none(),
        "Release packages must not enable update-fixture"
    );
    let test_build = std::env::var_os("THALVI_BUILD");
    assert!(
        !cfg!(feature = "update-fixture") || test_build.is_none(),
        "Test packages must not enable update-fixture"
    );
    if let Some(build) = test_build {
        // A non-UTF-8 value becomes replacement characters and then fails the format check below.
        let build = build.to_string_lossy();
        assert!(
            is_test_build_stamp(&build),
            "THALVI_BUILD must be pr:<pull request number>:<commit>, got {build:?}"
        );
    }
    tauri_build::build();
}

/// Whether `THALVI_BUILD` has the `pr:<N>:<commit>` form a test build is stamped with.
fn is_test_build_stamp(build: &str) -> bool {
    let Some((pr, commit)) = build
        .strip_prefix("pr:")
        .and_then(|rest| rest.split_once(':'))
    else {
        return false;
    };
    pr.bytes().all(|byte| byte.is_ascii_digit())
        && pr.parse::<u32>().is_ok_and(|pr| pr > 0)
        && commit.len() >= 7
        && commit.len() <= 40
        && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
}
