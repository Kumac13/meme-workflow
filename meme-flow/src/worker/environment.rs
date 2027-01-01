//! 担当に渡す環境変数。呼んだ側の会話の印や、関係の無い資格が混ざらないように、渡すものを名前で挙げる。
//! `*` で終わるものは、その前までが同じ名前のすべて。

use std::ffi::OsString;

/// 製品と、担当が動かすコマンドが使うもの。
const COMMON: &[&str] = &[
    // 利用者とシェル
    "HOME", "USER", "LOGNAME", "SHELL", "PATH", "TMPDIR", "TERM", "LANG", "LC_*", "TZ", "XDG_*", "__CF_USER_TEXT_ENCODING",
    // 通信
    "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "all_proxy", "no_proxy",
    "SSL_CERT_FILE", "SSL_CERT_DIR", "NIX_SSL_CERT_FILE", "NODE_EXTRA_CA_CERTS",
    // git と gh。gh は、Task の担当も PR を見るのに使う
    "SSH_AUTH_SOCK", "GIT_SSH_COMMAND", "GIT_CONFIG_GLOBAL", "GH_CONFIG_DIR", "GH_HOST", "GH_TOKEN", "GITHUB_TOKEN",
    // 開発の道具の置き場
    "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN", "GOPATH", "GOROOT", "JAVA_HOME", "ANDROID_HOME", "NVM_DIR", "FNM_DIR", "FNM_MULTISHELL_PATH",
    "PNPM_HOME", "BUN_INSTALL", "VOLTA_HOME", "PYENV_ROOT", "RBENV_ROOT", "ASDF_DIR", "ASDF_DATA_DIR", "MISE_DATA_DIR", "MISE_CONFIG_DIR",
    "HOMEBREW_PREFIX", "HOMEBREW_CELLAR", "HOMEBREW_REPOSITORY", "DEVELOPER_DIR", "SDKROOT", "DOCKER_HOST",
];

/// Claude Code の置き場・認証・接続先・モデルと、利用者が選んだ通信の控え方。
const CLAUDE: &[&str] = &[
    "CLAUDE_CONFIG_DIR", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "ANTHROPIC_CUSTOM_HEADERS", "ANTHROPIC_PROFILE",
    "ANTHROPIC_CONFIG_DIR", "ANTHROPIC_ORGANIZATION_ID", "ANTHROPIC_WORKSPACE_ID", "ANTHROPIC_FEDERATION_*", "ANTHROPIC_IDENTITY_TOKEN*",
    "ANTHROPIC_SERVICE_ACCOUNT_ID", "ANTHROPIC_DEFAULT_*", "CLAUDE_CODE_OAUTH_*", "CLAUDE_CODE_CLIENT_*", "CLAUDE_CODE_CERT_STORE",
    "CLAUDE_CODE_USE_*", "CLAUDE_CODE_SKIP_*", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "DISABLE_TELEMETRY", "DISABLE_ERROR_REPORTING",
    "DISABLE_AUTOUPDATER", "DO_NOT_TRACK",
];

/// Claude Code をクラウド経由で使う設定。どれかが立っているときだけ、クラウドの資格も渡す。
const CLOUDS: &[&str] =
    &["CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY", "CLAUDE_CODE_USE_MANTLE", "CLAUDE_CODE_USE_ANTHROPIC_AWS"];
const CLOUD: &[&str] = &[
    "AWS_*", "ANTHROPIC_AWS_*", "ANTHROPIC_BEDROCK_*", "ANTHROPIC_VERTEX_*", "ANTHROPIC_FOUNDRY_*", "CLOUD_ML_REGION", "VERTEX_REGION_*",
    "GOOGLE_APPLICATION_CREDENTIALS", "GOOGLE_CLOUD_PROJECT", "GCLOUD_PROJECT", "CLOUDSDK_CONFIG", "AZURE_*",
];

const CODEX: &[&str] = &[
    "CODEX_HOME", "CODEX_API_KEY", "CODEX_ACCESS_TOKEN", "CODEX_CA_CERTIFICATE", "OPENAI_API_KEY", "OPENAI_BASE_URL", "OPENAI_ORGANIZATION",
    "OPENAI_PROJECT",
];

/// all のうち、担当に渡すもの。wanted は、MCP の登録が名前で参照しているもの。withheld は、親のモデルの鍵で、担当には渡さない。
pub fn passed(provider: &str, wanted: &[String], withheld: &[&str], all: impl Iterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    let all: Vec<_> = all.collect();
    let listed = |list: &[&str], name: &str| list.iter().any(|known| known.strip_suffix('*').map_or(*known == name, |head| name.starts_with(head)));
    let on = |value: &OsString| !matches!(value.to_str(), Some("" | "0" | "false"));
    let cloud = all.iter().any(|(name, value)| name.to_str().is_some_and(|n| CLOUDS.contains(&n)) && on(value));
    let passes = |name: &str| {
        let own = match provider {
            "claude" => listed(CLAUDE, name) || (cloud && listed(CLOUD, name)),
            _ => listed(CODEX, name),
        };
        // meme-flow のもの(呼んだ側のエージェントや試行の印)は、参照されていても渡さない
        (!withheld.contains(&name) && (own || listed(COMMON, name))) || (!name.starts_with("MEME_FLOW_") && wanted.iter().any(|w| w == name))
    };
    all.into_iter().filter(|(name, _)| name.to_str().is_some_and(passes)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_variables_reach_the_worker() {
        let pass = |provider: &str, wanted: &[&str], more: &[&str]| {
            let names = [
                "HOME", "PATH", "LC_ALL", "SSH_AUTH_SOCK", "CLAUDE_CONFIG_DIR", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CODEX_HOME", "AWS_PROFILE",
                // 呼んだ側の会話のものと、関係の無いもの
                "MEME_FLOW_RUN", "MEME_FLOW_AGENT", "MEME_FLOW_TOKEN", "MEME_WORKFLOW_TOKEN", "CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_CHILD_SESSION",
                "CLAUDE_CODE_MESSAGING_TOKEN", "CLAUDE_CODE_MESSAGING_SOCKET", "CLAUDE_PID", "CODEX_THREAD_ID", "TMUX_PANE", "GTD_KEY", "OTHER_SECRET",
            ];
            let all = names.iter().chain(more).map(|n| ((*n).into(), "1".into()));
            let wanted: Vec<String> = wanted.iter().map(|w| w.to_string()).collect();
            let names = passed(provider, &wanted, &["ANTHROPIC_API_KEY"], all).into_iter().map(|(n, _)| n.into_string().unwrap());
            names.collect::<Vec<_>>().join(" ")
        };
        assert_eq!(pass("claude", &[], &[]), "HOME PATH LC_ALL SSH_AUTH_SOCK CLAUDE_CONFIG_DIR ANTHROPIC_AUTH_TOKEN");
        assert_eq!(pass("codex", &["GTD_KEY", "MEME_FLOW_RUN"], &[]), "HOME PATH LC_ALL SSH_AUTH_SOCK CODEX_HOME GTD_KEY");
        assert!(pass("claude", &[], &["CLAUDE_CODE_USE_BEDROCK"]).contains("AWS_PROFILE"));
    }
}
