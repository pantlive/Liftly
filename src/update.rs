//! GitHub Release 元数据和更新附件的校验。

pub const ASSET_BASE: &str = "https://github.com/pantlive/Liftly/releases/download/";
const MAX_EXE_SIZE: usize = 20 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub url: String,
    pub size: usize,
}

fn parse_version(version: &str) -> Option<(u32, u32, u32)> {
    fn component(part: &str) -> Option<u32> {
        part.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then_some(())?;
        part.parse().ok()
    }

    let mut parts = version.strip_prefix('v').unwrap_or(version).split('.');
    let version = (
        component(parts.next()?)?,
        component(parts.next()?)?,
        component(parts.next()?)?,
    );
    parts.next().is_none().then_some(version)
}

pub fn is_newer(remote: &str, current: &str) -> bool {
    matches!((parse_version(remote), parse_version(current)),
        (Some(remote), Some(current)) if remote > current)
}

pub fn parse_latest_release(input: &str) -> Option<Release> {
    let mut json = Json(input);
    let fields = json.object()?;
    if !json.0.trim().is_empty() {
        return None;
    }
    let field = |key| {
        fields
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| *value)
    };
    if field("draft")? != "false" || field("prerelease")? != "false" {
        return None;
    }
    let tag = Json(field("tag_name")?).string()?;
    tag.strip_prefix('v')?;
    parse_version(tag)?;
    let url = format!("{ASSET_BASE}{tag}/liftly.exe");
    let mut assets = Json(field("assets")?);
    assets.take('[')?;
    let mut release = None;
    assets.list(']', |json| {
        let asset = json.value(0)?;
        let mut asset = Json(asset);
        if !asset.0.starts_with('{') || release.is_some() {
            return Some(());
        }
        let fields = asset.object()?;
        let field = |key| {
            fields
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| *value)
        };
        if field("name") != Some(r#""liftly.exe""#) {
            return Some(());
        }
        let size = field("size")?.parse::<usize>().ok()?;
        // 只接受当前标签下的固定附件，避免链接指向仓库内的其他发行包。
        if Json(field("browser_download_url")?).string()? != url
            || !(2..=MAX_EXE_SIZE).contains(&size)
        {
            return None;
        }
        release = Some(Release {
            tag: tag.to_owned(),
            url: url.clone(),
            size,
        });
        Some(())
    })?;
    release
}

impl Release {
    pub fn valid_download(&self, bytes: &[u8]) -> bool {
        bytes.len() == self.size && bytes.len() <= MAX_EXE_SIZE && bytes.starts_with(b"MZ")
    }
}

/// 转义传给 CreateProcessW 的单个参数，保留引号和它前面的反斜杠。
pub fn quote_windows_argument(line: &mut Vec<u16>, argument: impl IntoIterator<Item = u16>) {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    line.push(QUOTE);
    let mut slashes = 0;
    for unit in argument {
        if unit == SLASH {
            slashes += 1;
            continue;
        }
        if unit == QUOTE {
            slashes = slashes * 2 + 1;
        }
        line.extend(std::iter::repeat_n(SLASH, slashes));
        line.push(unit);
        slashes = 0;
    }
    line.extend(std::iter::repeat_n(SLASH, 2 * slashes));
    line.push(QUOTE);
}

/// 仅为 Release 字段保留原始切片。扫描时识别嵌套和转义，避免将发布说明中的文字当成字段。
struct Json<'a>(&'a str);

impl<'a> Json<'a> {
    fn take(&mut self, ch: char) -> Option<()> {
        self.0 = self.0.trim_start();
        self.0 = self.0.strip_prefix(ch)?;
        Some(())
    }

    fn string(&mut self) -> Option<&'a str> {
        self.take('"')?;
        let mut escaped = false;
        for (index, byte) in self.0.bytes().enumerate() {
            match byte {
                0..=31 => return None,
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => {
                    let value = &self.0[..index];
                    self.0 = &self.0[index + 1..];
                    return Some(value);
                }
                _ => {}
            }
        }
        None
    }

    fn list(&mut self, end: char, mut item: impl FnMut(&mut Self) -> Option<()>) -> Option<()> {
        if self.take(end).is_none() {
            loop {
                item(self)?;
                if self.take(end).is_some() {
                    break;
                }
                self.take(',')?;
            }
        }
        Some(())
    }

    fn object(&mut self) -> Option<Vec<(&'a str, &'a str)>> {
        let mut fields = Vec::new();
        self.take('{')?;
        self.list('}', |json| {
            fields.push(json.member(0)?);
            Some(())
        })?;
        Some(fields)
    }

    fn member(&mut self, depth: u8) -> Option<(&'a str, &'a str)> {
        let key = self.string()?;
        self.take(':')?;
        Some((key, self.value(depth)?))
    }

    fn value(&mut self, depth: u8) -> Option<&'a str> {
        if depth >= 32 {
            return None;
        }
        let start = self.0.trim_start();
        self.0 = start;
        match start.as_bytes().first()? {
            b'"' => {
                self.string()?;
            }
            b'{' => {
                self.take('{')?;
                self.list('}', |json| json.member(depth + 1).map(|_| ()))?;
            }
            b'[' => {
                self.take('[')?;
                self.list(']', |json| json.value(depth + 1).map(|_| ()))?;
            }
            _ => {
                let end = start
                    .find(|ch: char| ch.is_ascii_whitespace() || ",]}".contains(ch))
                    .unwrap_or(start.len());
                let value = &start[..end];
                if !matches!(value, "true" | "false" | "null") && value.parse::<f64>().is_err() {
                    return None;
                }
                self.0 = &start[end..];
            }
        }
        Some(start[..start.len() - self.0.len()].trim_end())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: &str = r#"{
        "author": {"login": "example", "tag_name": "v9.9.9"},
        "tag_name" : "v1.1.0",
        "draft": false,
        "prerelease": false,
        "assets": [
            {"name": "notes.txt", "size": 30},
            {"name": "liftly.exe", "uploader": {"id": 1}, "size": 491008,
             "browser_download_url": "https://example.com/releases/v1.1.0/liftly.exe"}
        ],
        "body": "Notes mentioning \"draft\": true, an emoji \ud83d\udc4b and brackets []{}"
    }"#;

    fn release_json() -> String {
        RELEASE.replace("https://example.com/releases/", ASSET_BASE)
    }

    #[test]
    fn compares_three_numeric_components() {
        assert!(is_newer("v1.10.0", "1.9.9"));
        assert!(is_newer("2.0.0", "v1.9.9"));
        assert!(!is_newer("v1.1.0", "1.1.0"));
        assert!(!is_newer("v1.0.9", "1.1.0"));
        for invalid in ["1.1", "v1.1.1-rc", "v1.1.1.1", "invalid", "v+1.1.1"] {
            assert!(!is_newer(invalid, "1.1.0"));
            assert!(!is_newer("v1.1.0", invalid));
        }
    }

    #[test]
    fn selects_the_release_executable() {
        let release = parse_latest_release(&release_json()).unwrap();
        assert_eq!(release.tag, "v1.1.0");
        assert_eq!(release.url, format!("{ASSET_BASE}v1.1.0/liftly.exe"));
        assert_eq!(release.size, 491008);
    }

    #[test]
    fn rejects_unusable_releases() {
        let json = release_json();
        for (original, replacement) in [
            ("\"draft\": false", "\"draft\": true"),
            ("\"prerelease\": false", "\"prerelease\": true"),
            ("\"name\": \"liftly.exe\"", "\"name\": \"other.exe\""),
            (ASSET_BASE, "https://example.com/"),
            ("/v1.1.0/liftly.exe", "/v1.0.0/liftly.exe"),
            ("491008", "20971521"),
            ("491008", "1"),
        ] {
            assert!(parse_latest_release(&json.replace(original, replacement)).is_none());
        }
        assert!(parse_latest_release(&json[..json.len() - 1]).is_none());
    }

    #[test]
    fn checks_download_size_and_signature() {
        let mut release = parse_latest_release(&release_json()).unwrap();
        release.size = 4;
        assert!(release.valid_download(b"MZ00"));
        assert!(!release.valid_download(b"MZ0"));
        assert!(!release.valid_download(b"MZ000"));
        assert!(!release.valid_download(b"PK00"));
    }

    #[test]
    fn quotes_windows_arguments_with_spaces_and_backslashes() {
        for (value, expected) in [
            ("", "\"\""),
            ("--wait-pid", "\"--wait-pid\""),
            (
                r"C:\Liftly Test\liftly.exe",
                r#""C:\Liftly Test\liftly.exe""#,
            ),
            (r"C:\Liftly Test\", r#""C:\Liftly Test\\""#),
            (r#"a\"b"#, r#""a\\\"b""#),
        ] {
            let mut line = Vec::new();
            quote_windows_argument(&mut line, value.encode_utf16());
            assert_eq!(String::from_utf16(&line).unwrap(), expected);
        }
    }
}
