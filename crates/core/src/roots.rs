use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct ResolvedRoot {
    pub volume: String,
    pub canonical: String,
    pub display: String,
    pub is_dir: bool,
}

fn drive_letter(text: &str) -> Option<char> {
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some((bytes[0] as char).to_ascii_uppercase())
    } else {
        None
    }
}

fn is_drive_absolute(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

fn cwd_drive(cwd: &Path) -> Result<char, String> {
    let text = cwd.to_string_lossy();
    drive_letter(&text).ok_or_else(|| format!("working directory has no drive letter: {text}"))
}

fn absolutize(input: &str, cwd: &Path) -> Result<PathBuf, String> {
    if input.starts_with(r"\\?\") || is_drive_absolute(input) {
        return Ok(PathBuf::from(input));
    }
    if input.starts_with('\\') || input.starts_with('/') {
        let drive = cwd_drive(cwd)?;
        let rest = input.trim_start_matches(['\\', '/']);
        return Ok(PathBuf::from(format!(r"{drive}:\{rest}")));
    }
    Ok(cwd.join(input))
}

fn normalize_display(input: &str) -> String {
    let mut display = input.replace('\\', "/");
    while display.len() > 1 && display.ends_with('/') && !display.ends_with(":/") {
        display.pop();
    }
    display
}

pub fn resolve_search_root(input: &str, cwd: &Path) -> Result<ResolvedRoot, String> {
    if input.is_empty() {
        return Err("empty search root".to_string());
    }
    let absolute = absolutize(input, cwd)?;
    let canonicalized = std::fs::canonicalize(&absolute)
        .map_err(|e| format!("{}: {}", input, e))?;
    let metadata = std::fs::metadata(&canonicalized)
        .map_err(|e| format!("{}: {}", input, e))?;
    let mut text = canonicalized.to_string_lossy().into_owned();
    if let Some(stripped) = text.strip_prefix(r"\\?\") {
        text = stripped.to_string();
    }
    let volume = drive_letter(&text)
        .ok_or_else(|| format!("unsupported non-drive search root: {input}"))?
        .to_string();
    if text.len() < 3 || !matches!(text.as_bytes()[2], b'\\' | b'/') {
        return Err(format!("unsupported drive-relative search root: {input}"));
    }
    let mut canonical = text[2..].replace('/', "\\");
    if !canonical.starts_with('\\') {
        canonical.insert(0, '\\');
    }
    while canonical.len() > 1 && canonical.ends_with('\\') {
        canonical.pop();
    }
    Ok(ResolvedRoot {
        volume,
        canonical,
        display: normalize_display(input),
        is_dir: metadata.is_dir(),
    })
}

pub fn windows_absolute_path(volume: &str, canonical: &str) -> String {
    if canonical == "\\" || canonical == "\\." {
        format!(r"{volume}:\")
    } else {
        format!("{}:{}", volume, canonical)
    }
}

pub fn rewrite_rg_glob(pattern: &str, cwd_canonical: &str) -> String {
    let (negative, body) = if let Some(rest) = pattern.strip_prefix('!') {
        ("!", rest)
    } else {
        ("", pattern)
    };
    if !body.contains('/') {
        return pattern.to_string();
    }
    let body = body.strip_prefix('/').unwrap_or(body);
    let cwd = cwd_canonical
        .trim_start_matches('\\')
        .trim_end_matches('\\')
        .replace('\\', "/");
    let rewritten = if cwd.is_empty() {
        body.to_string()
    } else {
        format!("{}/{}", cwd, body)
    };
    format!("{}{}", negative, rewritten)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rg_globs_are_rebased_to_the_invoking_cwd() {
        assert_eq!(
            rewrite_rg_glob("src/*.rs", r"\Users\me\repo"),
            "Users/me/repo/src/*.rs"
        );
        assert_eq!(
            rewrite_rg_glob("/src/*.rs", r"\Users\me\repo"),
            "Users/me/repo/src/*.rs"
        );
        assert_eq!(
            rewrite_rg_glob("!**/target/**", r"\Users\me\repo"),
            "!Users/me/repo/**/target/**"
        );
        assert_eq!(rewrite_rg_glob("*.rs", r"\Users\me\repo"), "*.rs");
        assert_eq!(rewrite_rg_glob("src/*.rs", r"\"), "src/*.rs");
    }

    #[test]
    fn absolute_volume_path_is_host_facing() {
        assert_eq!(windows_absolute_path("C", r"\Users\me"), r"C:\Users\me");
        assert_eq!(windows_absolute_path("D", r"\"), r"D:\");
    }
}
