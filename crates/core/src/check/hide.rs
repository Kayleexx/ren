const FOLDERS: [&str; 6] = [".aws", ".ssh", ".gnupg", ".kube", ".docker", ".azure"];

const SHOWN: [&str; 24] = [
    ".babelrc",
    ".babelrc.json",
    ".browserslistrc",
    ".clippy.toml",
    ".coveragerc",
    ".dockerignore",
    ".editorconfig",
    ".env.example",
    ".env.sample",
    ".eslintignore",
    ".eslintrc",
    ".eslintrc.js",
    ".eslintrc.json",
    ".flake8",
    ".gitattributes",
    ".gitignore",
    ".gitmodules",
    ".mocharc.json",
    ".npmignore",
    ".prettierrc",
    ".pylintrc",
    ".python-version",
    ".rustfmt.toml",
    ".swcrc",
];

const PLAIN: [&str; 9] = [
    "", ".txt", ".json", ".yaml", ".yml", ".env", ".toml", ".ini", ".cfg",
];

pub(super) fn folder(name: &str) -> bool {
    FOLDERS.contains(&name)
}

pub(super) fn file(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if name.starts_with('.') {
        return !SHOWN.contains(&name.as_str());
    }
    let stem = name.rfind('.').map_or(name.as_str(), |at| &name[..at]);
    let ends = &name[stem.len()..];
    PLAIN.contains(&ends)
        && ["token", "tokens", "secret", "secrets"]
            .iter()
            .any(|word| stem.ends_with(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_files_and_token_files_are_hidden_and_tool_settings_and_code_are_not() {
        for hidden in [".deploy", ".Env.live", "api_token.txt", "secrets.yaml"] {
            assert!(file(hidden), "{hidden}");
        }
        for shown in [
            ".eslintrc",
            ".env.example",
            "token.py",
            "secrets.rs",
            "tokens.md",
        ] {
            assert!(!file(shown), "{shown}");
        }
        assert!(folder(".ssh") && !folder(".github"));
    }
}
