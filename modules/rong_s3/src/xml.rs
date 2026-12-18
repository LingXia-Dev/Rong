//! Minimal, zero-dependency XML parser for S3 `ListBucketResult` and `<Error>` responses.

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct RawListObject {
    pub key: String,
    pub size: u64,
    pub last_modified: String,
    pub etag: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedListPage {
    pub contents: Vec<RawListObject>,
    pub is_truncated: bool,
    pub next_continuation_token: Option<String>,
}

pub(crate) fn unescape_xml(raw: &str) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;

    while let Some(idx) = rest.find(['&', '<']) {
        out.push_str(&rest[..idx]);
        rest = &rest[idx..];

        if let Some(after_cdata) = rest.strip_prefix("<![CDATA[") {
            let end = after_cdata
                .find("]]>")
                .ok_or_else(|| "unterminated CDATA section".to_owned())?;
            out.push_str(&after_cdata[..end]);
            rest = &after_cdata[end + 3..];
            continue;
        }

        if rest.starts_with('<') {
            return Err("unexpected '<' inside XML text element".to_owned());
        }

        // Starts with '&'
        let semi = rest
            .find(';')
            .ok_or_else(|| "unterminated XML entity reference".to_owned())?;
        let entity = &rest[1..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                let code = u32::from_str_radix(&entity[2..], 16)
                    .map_err(|_| format!("invalid hex XML entity '&{entity};'"))?;
                let ch = char::from_u32(code)
                    .ok_or_else(|| format!("invalid Unicode scalar in '&{entity};'"))?;
                out.push(ch);
            }
            _ if entity.starts_with('#') => {
                let code = entity[1..]
                    .parse::<u32>()
                    .map_err(|_| format!("invalid decimal XML entity '&{entity};'"))?;
                let ch = char::from_u32(code)
                    .ok_or_else(|| format!("invalid Unicode scalar in '&{entity};'"))?;
                out.push(ch);
            }
            other => return Err(format!("unknown XML entity '&{other};'")),
        }
        rest = &rest[semi + 1..];
    }

    out.push_str(rest);
    Ok(out)
}

#[derive(Debug, PartialEq, Eq)]
enum XmlToken<'a> {
    Start(&'a str),
    End(&'a str),
    Empty(&'a str),
    Text(&'a str),
}

struct XmlTokenizer<'a> {
    rest: &'a str,
}

impl<'a> XmlTokenizer<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            rest: input.trim_start_matches('\u{feff}'),
        }
    }

    fn local_tag_name(raw_tag: &'a str) -> &'a str {
        let name = raw_tag
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        name.rsplit_once(':').map_or(name, |(_, local)| local)
    }

    fn next_token(&mut self) -> Result<Option<XmlToken<'a>>, String> {
        loop {
            if self.rest.is_empty() {
                return Ok(None);
            }

            if !self.rest.starts_with('<') {
                // Consume text up to next '<', keeping CDATA sections intact inside text if followed.
                let mut pos = 0usize;
                let bytes = self.rest.as_bytes();
                while pos < bytes.len() {
                    if bytes[pos] == b'<' {
                        if self.rest[pos..].starts_with("<![CDATA[") {
                            let end = self.rest[pos + 9..]
                                .find("]]>")
                                .ok_or_else(|| "unterminated CDATA section".to_owned())?;
                            pos += 9 + end + 3;
                            continue;
                        }
                        break;
                    }
                    pos += 1;
                }
                let text = &self.rest[..pos];
                self.rest = &self.rest[pos..];
                return Ok(Some(XmlToken::Text(text)));
            }

            if let Some(after_comment) = self.rest.strip_prefix("<!--") {
                let end = after_comment
                    .find("-->")
                    .ok_or_else(|| "unterminated XML comment".to_owned())?;
                self.rest = &after_comment[end + 3..];
                continue;
            }

            if let Some(after_pi) = self.rest.strip_prefix("<?") {
                let end = after_pi
                    .find("?>")
                    .ok_or_else(|| "unterminated XML processing instruction".to_owned())?;
                self.rest = &after_pi[end + 2..];
                continue;
            }

            if self.rest.starts_with("<![CDATA[") {
                let end = self.rest[9..]
                    .find("]]>")
                    .ok_or_else(|| "unterminated CDATA section".to_owned())?;
                let cdata_end = 9 + end + 3;
                // Merge with any trailing text before the next tag
                let next_tag = self.rest[cdata_end..]
                    .find('<')
                    .map_or(self.rest.len(), |off| cdata_end + off);
                let slice = &self.rest[..next_tag];
                self.rest = &self.rest[next_tag..];
                return Ok(Some(XmlToken::Text(slice)));
            }

            if let Some(after_decl) = self.rest.strip_prefix("<!") {
                let end = after_decl
                    .find('>')
                    .ok_or_else(|| "unterminated XML declaration".to_owned())?;
                self.rest = &after_decl[end + 1..];
                continue;
            }

            // Standard start, end, or self-closing tag (respecting quoted attributes)
            let mut idx = 1usize;
            let bytes = self.rest.as_bytes();
            let mut quote: Option<u8> = None;
            while idx < bytes.len() {
                let b = bytes[idx];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    break;
                }
                idx += 1;
            }
            if idx >= bytes.len() {
                return Err("unterminated XML tag".to_owned());
            }

            let inside = self.rest[1..idx].trim();
            self.rest = &self.rest[idx + 1..];

            if let Some(end_tag) = inside.strip_prefix('/') {
                let name = Self::local_tag_name(end_tag.trim());
                return Ok(Some(XmlToken::End(name)));
            }

            let is_empty = inside.ends_with('/');
            let name = Self::local_tag_name(inside);
            if name.is_empty() {
                return Err("empty XML tag name".to_owned());
            }
            if is_empty {
                return Ok(Some(XmlToken::Empty(name)));
            } else {
                return Ok(Some(XmlToken::Start(name)));
            }
        }
    }
}

pub(crate) fn parse_list_bucket_result(xml: &str) -> Result<ParsedListPage, String> {
    let mut tok = XmlTokenizer::new(xml);
    let mut stack: Vec<&str> = Vec::new();
    let mut page = ParsedListPage::default();
    let mut current_obj: Option<RawListObject> = None;
    let mut text_buf = String::new();
    let mut saw_root = false;

    while let Some(token) = tok.next_token()? {
        match token {
            XmlToken::Start(name) => {
                if stack.is_empty() {
                    if name != "ListBucketResult" {
                        return Err(format!(
                            "unexpected S3 XML root '<{name}>', expected '<ListBucketResult>'"
                        ));
                    }
                    saw_root = true;
                } else if stack.len() == 1 && name == "Contents" {
                    current_obj = Some(RawListObject::default());
                }
                stack.push(name);
                text_buf.clear();
            }
            XmlToken::Empty(name) => {
                if stack.len() == 2
                    && stack[1] == "Contents"
                    && name == "ETag"
                    && let Some(obj) = current_obj.as_mut()
                {
                    obj.etag = Some(String::new());
                }
            }
            XmlToken::Text(raw) => {
                text_buf.push_str(&unescape_xml(raw)?);
            }
            XmlToken::End(name) => {
                let open = stack
                    .pop()
                    .ok_or_else(|| format!("unexpected closing tag '</{name}>'"))?;
                if open != name {
                    return Err(format!(
                        "mismatched XML tag: opened '<{open}>', closed '</{name}>'"
                    ));
                }

                if stack.len() == 1 && stack[0] == "ListBucketResult" {
                    match name {
                        "IsTruncated" => {
                            page.is_truncated = text_buf.trim().eq_ignore_ascii_case("true");
                        }
                        "NextContinuationToken" => {
                            let val = text_buf.clone();
                            if !val.is_empty() {
                                page.next_continuation_token = Some(val);
                            }
                        }
                        "Contents" => {
                            if let Some(obj) = current_obj.take() {
                                page.contents.push(obj);
                            }
                        }
                        _ => {}
                    }
                } else if stack.len() == 2
                    && stack[1] == "Contents"
                    && let Some(obj) = current_obj.as_mut()
                {
                    match name {
                        "Key" => obj.key = text_buf.clone(),
                        "Size" => {
                            obj.size = text_buf.trim().parse::<u64>().map_err(|e| {
                                format!("invalid S3 object Size '{}': {e}", text_buf.trim())
                            })?;
                        }
                        "LastModified" => obj.last_modified = text_buf.trim().to_owned(),
                        "ETag" => obj.etag = Some(text_buf.trim().to_owned()),
                        _ => {}
                    }
                }
                text_buf.clear();
            }
        }
    }

    if !saw_root || !stack.is_empty() {
        return Err("incomplete S3 ListBucketResult XML".to_owned());
    }

    Ok(page)
}

pub(crate) fn parse_s3_error(xml: &str) -> Option<(String, String)> {
    let mut tok = XmlTokenizer::new(xml);
    let mut stack: Vec<&str> = Vec::new();
    let mut text_buf = String::new();
    let mut code = None;
    let mut message = None;

    while let Ok(Some(token)) = tok.next_token() {
        match token {
            XmlToken::Start(name) => {
                stack.push(name);
                text_buf.clear();
            }
            XmlToken::Empty(_) => {}
            XmlToken::Text(raw) => {
                if let Ok(unescaped) = unescape_xml(raw) {
                    text_buf.push_str(&unescaped);
                }
            }
            XmlToken::End(name) => {
                let open = stack.pop()?;
                if open != name {
                    return None;
                }
                if stack.len() == 1 && stack[0] == "Error" {
                    match name {
                        "Code" => code = Some(text_buf.trim().to_owned()),
                        "Message" => message = Some(text_buf.trim().to_owned()),
                        _ => {}
                    }
                }
                text_buf.clear();
            }
        }
    }

    match (code, message) {
        (Some(c), Some(m)) if !c.is_empty() => Some((c, m)),
        (Some(c), None) if !c.is_empty() => Some((c, String::new())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_list_bucket_result_with_entities_and_nested_owner() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
            <Name>test-bucket</Name>
            <Prefix>dir/</Prefix>
            <KeyCount>2</KeyCount>
            <MaxKeys>2</MaxKeys>
            <IsTruncated>true</IsTruncated>
            <NextContinuationToken>tok&amp;2</NextContinuationToken>
            <Contents>
                <Key>dir/a&amp;b &lt;1&gt; &#x4E2D;.txt</Key>
                <LastModified>2026-12-17T00:00:00.000Z</LastModified>
                <ETag>&quot;deadbeef&quot;</ETag>
                <Size>128</Size>
                <Owner>
                    <ID>owner-id</ID>
                    <DisplayName>owner</DisplayName>
                </Owner>
                <StorageClass>STANDARD</StorageClass>
            </Contents>
            <Contents>
                <Key><![CDATA[dir/cdata<&>.bin]]></Key>
                <LastModified>2026-12-17T01:02:03.000Z</LastModified>
                <Size>0</Size>
            </Contents>
        </ListBucketResult>"#;

        let parsed = parse_list_bucket_result(xml).expect("valid ListBucketResult");
        assert!(parsed.is_truncated);
        assert_eq!(parsed.next_continuation_token.as_deref(), Some("tok&2"));
        assert_eq!(parsed.contents.len(), 2);
        assert_eq!(parsed.contents[0].key, "dir/a&b <1> 中.txt");
        assert_eq!(parsed.contents[0].size, 128);
        assert_eq!(parsed.contents[0].etag.as_deref(), Some("\"deadbeef\""));
        assert_eq!(parsed.contents[1].key, "dir/cdata<&>.bin");
        assert_eq!(parsed.contents[1].size, 0);
        assert_eq!(parsed.contents[1].etag, None);
    }

    #[test]
    fn parses_s3_error_payload() {
        let err_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <Error>
            <Code>NoSuchKey</Code>
            <Message>The specified key does not exist.</Message>
            <Key>missing.txt</Key>
        </Error>"#;
        assert_eq!(
            parse_s3_error(err_xml),
            Some((
                "NoSuchKey".to_owned(),
                "The specified key does not exist.".to_owned()
            ))
        );
    }
}
