use shadow_rs::shadow;

shadow!(build);

const GIT_VERSION: &str = {
    if build::COMMITS_SINCE_TAG == 0 {
        if build::TAG.is_empty() {
            if build::SHORT_COMMIT.is_empty() {
                build::PKG_VERSION
            } else {
                build::SHORT_COMMIT
            }
        } else {
            build::TAG
        }
    } else if build::LAST_TAG.is_empty() {
        shadow_rs::formatcp!("{}-g{}", build::PKG_VERSION, build::SHORT_COMMIT)
    } else {
        shadow_rs::formatcp!(
            "{}-{}-g{}",
            build::LAST_TAG,
            build::COMMITS_SINCE_TAG,
            build::SHORT_COMMIT
        )
    }
};

pub const VERSION: &str = match option_env!("WOOM_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => GIT_VERSION,
};

pub use build::BUILD_TIME_3339;

pub const COMMIT_HASH: &str = match option_env!("WOOM_COMMIT_HASH") {
    Some(commit) if !commit.is_empty() => commit,
    _ => build::COMMIT_HASH,
};

pub fn full_version() -> String {
    format!("{VERSION}\ncommit: {COMMIT_HASH}\nbuild_time: {BUILD_TIME_3339}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_never_empty() {
        assert!(!VERSION.is_empty());
        let full = full_version();
        assert!(full.starts_with(VERSION));
        assert!(full.contains("\ncommit: "));
        assert!(full.contains("\nbuild_time: "));
    }
}
