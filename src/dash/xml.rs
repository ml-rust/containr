//! Strict, bounded, pure-Rust XML parser for MPEG-DASH manifests.

use std::collections::HashMap;

use crate::error::{Container, Error, Result};

/// Maximum XML element nesting depth allowed when parsing a DASH manifest.
pub const MAX_XML_DEPTH: usize = 64;

/// Maximum number of attributes allowed on a single XML element.
pub(crate) const MAX_XML_ATTRIBUTES: usize = 128;

/// Maximum total number of XML elements allowed in a single manifest.
pub(crate) const MAX_XML_ELEMENTS: usize = 200_000;

/// A parsed XML element node.
#[derive(Clone, Debug)]
pub(crate) struct XmlElement {
    pub(crate) name: String,
    pub(crate) attrs: Vec<(String, String)>,
    pub(crate) children: Vec<XmlElement>,
    pub(crate) text: String,
    pub(crate) path: String,
    pub(crate) offset: u64,
}

impl XmlElement {
    pub(crate) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn child(&self, name: &str) -> Option<&XmlElement> {
        self.children.iter().find(|c| c.name == name)
    }

    pub(crate) fn children_named<'a>(
        &'a self,
        name: &'a str,
    ) -> impl Iterator<Item = &'a XmlElement> {
        self.children.iter().filter(move |c| c.name == name)
    }
}

fn xml_malformed(path: &str, offset: u64, reason: impl Into<String>) -> Error {
    Error::Malformed {
        container: Container::Dash,
        path: path.to_string(),
        offset,
        reason: reason.into(),
    }
}

fn xml_too_large(path: &str, declared: u64, limit: u64) -> Error {
    Error::TooLarge {
        container: Container::Dash,
        path: path.to_string(),
        declared,
        limit,
    }
}

struct XmlScanner<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
    base_offset: u64,
    total_elements: usize,
}

struct OpenFrame {
    elem: XmlElement,
    child_counts: HashMap<String, usize>,
}

impl<'a> XmlScanner<'a> {
    fn new(input: &'a str) -> Self {
        let (body, base_offset) = match input.strip_prefix('\u{feff}') {
            Some(rest) => (rest, 3u64),
            None => (input, 0u64),
        };
        Self {
            input: body,
            bytes: body.as_bytes(),
            pos: 0,
            base_offset,
            total_elements: 0,
        }
    }

    fn byte_offset(&self) -> u64 {
        self.base_offset + self.pos as u64
    }

    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && is_xml_ws(self.bytes[self.pos]) {
            self.pos += 1;
        }
    }

    fn skip_comment(&mut self, path: &str) -> Result<()> {
        let start = self.byte_offset();
        self.pos += 4; // skip "<!--"
        let Some(rel_end) = self.rest().find("-->") else {
            return Err(xml_malformed(path, start, "unclosed XML comment"));
        };
        if self.rest()[..rel_end].contains("--") {
            return Err(xml_malformed(path, start, "comment contains `--`"));
        }
        self.pos += rel_end + 3;
        Ok(())
    }

    fn skip_pi(&mut self, path: &str) -> Result<()> {
        let start = self.byte_offset();
        self.pos += 2; // skip "<?"
        let Some(rel_end) = self.rest().find("?>") else {
            return Err(xml_malformed(
                path,
                start,
                "unclosed processing instruction",
            ));
        };
        self.pos += rel_end + 2;
        Ok(())
    }

    fn read_cdata(&mut self, path: &str) -> Result<&'a str> {
        let start = self.byte_offset();
        self.pos += 9; // skip "<![CDATA["
        let Some(rel_end) = self.rest().find("]]>") else {
            return Err(xml_malformed(path, start, "unclosed CDATA section"));
        };
        let content = &self.rest()[..rel_end];
        self.pos += rel_end + 3;
        Ok(content)
    }

    fn read_name(&mut self, path: &str) -> Result<&'a str> {
        let start = self.pos;
        if start >= self.bytes.len() || !is_name_start(self.bytes[start]) {
            return Err(xml_malformed(path, self.byte_offset(), "expected XML name"));
        }
        self.pos += 1;
        while self.pos < self.bytes.len() && is_name_char(self.bytes[self.pos]) {
            self.pos += 1;
        }
        Ok(&self.input[start..self.pos])
    }

    fn read_attributes(&mut self, path: &str) -> Result<(Vec<(String, String)>, bool)> {
        let mut attrs: Vec<(String, String)> = Vec::new();
        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err(xml_malformed(
                    path,
                    self.byte_offset(),
                    "unclosed start tag",
                ));
            }
            if self.rest().starts_with("/>") {
                self.pos += 2;
                return Ok((attrs, true));
            }
            if self.bytes[self.pos] == b'>' {
                self.pos += 1;
                return Ok((attrs, false));
            }
            if attrs.len() >= MAX_XML_ATTRIBUTES {
                return Err(xml_too_large(
                    path,
                    attrs.len() as u64 + 1,
                    MAX_XML_ATTRIBUTES as u64,
                ));
            }
            let attr_name = self.read_name(path)?;
            if attrs.iter().any(|(k, _)| k == attr_name) {
                return Err(xml_malformed(
                    path,
                    self.byte_offset(),
                    format!("duplicate attribute `{attr_name}`"),
                ));
            }
            self.skip_ws();
            if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'=' {
                return Err(xml_malformed(
                    path,
                    self.byte_offset(),
                    format!("expected `=` after attribute `{attr_name}`"),
                ));
            }
            self.pos += 1;
            self.skip_ws();
            let raw_val = self.read_quoted_value(path, attr_name)?;
            let unescaped = unescape_xml(raw_val, path, self.byte_offset())?;
            attrs.push((attr_name.to_string(), unescaped));
        }
    }

    fn read_quoted_value(&mut self, path: &str, attr_name: &str) -> Result<&'a str> {
        let start_off = self.byte_offset();
        let Some(&quote) = self.bytes.get(self.pos) else {
            return Err(xml_malformed(
                path,
                start_off,
                format!("missing quote for attribute `{attr_name}`"),
            ));
        };
        if quote != b'"' && quote != b'\'' {
            return Err(xml_malformed(
                path,
                start_off,
                format!("attribute `{attr_name}` value must be quoted"),
            ));
        }
        self.pos += 1;
        let val_start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != quote {
            if self.bytes[self.pos] == b'<' {
                return Err(xml_malformed(
                    path,
                    self.byte_offset(),
                    format!("`<` is not allowed in attribute `{attr_name}` value"),
                ));
            }
            self.pos += 1;
        }
        if self.pos >= self.bytes.len() {
            return Err(xml_malformed(
                path,
                start_off,
                format!("unclosed quote for attribute `{attr_name}`"),
            ));
        }
        let val = &self.input[val_start..self.pos];
        self.pos += 1;
        Ok(val)
    }

    fn next_child_path(
        &mut self,
        stack: &mut [OpenFrame],
        name: &str,
        offset: u64,
    ) -> Result<String> {
        self.total_elements += 1;
        if self.total_elements > MAX_XML_ELEMENTS {
            return Err(xml_too_large(
                name,
                self.total_elements as u64,
                MAX_XML_ELEMENTS as u64,
            ));
        }
        let _ = offset;
        match stack.last_mut() {
            None => Ok(name.to_string()),
            Some(parent) => {
                let count = parent.child_counts.entry(name.to_string()).or_insert(0);
                *count += 1;
                Ok(format!("{}/{}[{}]", parent.elem.path, name, *count))
            }
        }
    }

    fn handle_open_tag(&mut self, stack: &mut Vec<OpenFrame>) -> Result<Option<XmlElement>> {
        let start_off = self.byte_offset();
        let parent_path = stack
            .last()
            .map_or("", |f| f.elem.path.as_str())
            .to_string();
        self.pos += 1; // skip '<'
        let name = self.read_name(&parent_path)?;
        let path = self.next_child_path(stack, name, start_off)?;
        if stack.len() + 1 > MAX_XML_DEPTH {
            return Err(xml_too_large(
                &path,
                (stack.len() + 1) as u64,
                MAX_XML_DEPTH as u64,
            ));
        }
        let (attrs, self_closing) = self.read_attributes(&path)?;
        let elem = XmlElement {
            name: name.to_string(),
            attrs,
            children: Vec::new(),
            text: String::new(),
            path,
            offset: start_off,
        };
        if self_closing {
            if let Some(parent) = stack.last_mut() {
                parent.elem.children.push(elem);
                Ok(None)
            } else {
                Ok(Some(elem))
            }
        } else {
            stack.push(OpenFrame {
                elem,
                child_counts: HashMap::new(),
            });
            Ok(None)
        }
    }

    fn handle_close_tag(&mut self, stack: &mut Vec<OpenFrame>) -> Result<Option<XmlElement>> {
        let start_off = self.byte_offset();
        let expected_path = stack
            .last()
            .map_or("", |f| f.elem.path.as_str())
            .to_string();
        self.pos += 2; // skip "</"
        let close_name = self.read_name(&expected_path)?;
        self.skip_ws();
        if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'>' {
            return Err(xml_malformed(
                &expected_path,
                self.byte_offset(),
                "expected `>` in closing tag",
            ));
        }
        self.pos += 1;
        let Some(frame) = stack.pop() else {
            return Err(xml_malformed(
                close_name,
                start_off,
                format!("unexpected closing tag `</{close_name}>`"),
            ));
        };
        if frame.elem.name != close_name {
            return Err(xml_malformed(
                &frame.elem.path,
                start_off,
                format!(
                    "mismatched closing tag `</{close_name}>`, expected `</{}>`",
                    frame.elem.name
                ),
            ));
        }
        if let Some(parent) = stack.last_mut() {
            parent.elem.children.push(frame.elem);
            Ok(None)
        } else {
            Ok(Some(frame.elem))
        }
    }

    fn skip_prolog(&mut self) -> Result<()> {
        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err(xml_malformed("MPD", self.byte_offset(), "empty XML input"));
            }
            if self.rest().starts_with("<?") {
                self.skip_pi("prolog")?;
            } else if self.rest().starts_with("<!--") {
                self.skip_comment("prolog")?;
            } else if self.rest().starts_with("<!DOCTYPE") {
                return Err(xml_malformed(
                    "prolog",
                    self.byte_offset(),
                    "DOCTYPE declarations are rejected",
                ));
            } else {
                break;
            }
        }
        Ok(())
    }

    fn skip_epilog(&mut self) -> Result<()> {
        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Ok(());
            }
            if self.rest().starts_with("<!--") {
                self.skip_comment("epilog")?;
            } else if self.rest().starts_with("<?") {
                self.skip_pi("epilog")?;
            } else {
                return Err(xml_malformed(
                    "epilog",
                    self.byte_offset(),
                    "unexpected trailing content after root element",
                ));
            }
        }
    }
}

/// Parses a single well-formed XML document into an [`XmlElement`] tree.
pub(crate) fn parse_xml(input: &str) -> Result<XmlElement> {
    let mut sc = XmlScanner::new(input);
    sc.skip_prolog()?;

    if !sc.rest().starts_with('<') || sc.rest().starts_with("</") {
        return Err(xml_malformed(
            "MPD",
            sc.byte_offset(),
            "expected root XML element",
        ));
    }

    let mut stack: Vec<OpenFrame> = Vec::new();
    let root = loop {
        if sc.pos >= sc.bytes.len() {
            let open_path = stack.last().map_or("MPD", |f| f.elem.path.as_str());
            return Err(xml_malformed(
                open_path,
                sc.byte_offset(),
                "unclosed XML element at end of input",
            ));
        }

        if sc.rest().starts_with("<!--") {
            let path = stack
                .last()
                .map_or("prolog", |f| f.elem.path.as_str())
                .to_string();
            sc.skip_comment(&path)?;
        } else if sc.rest().starts_with("<![CDATA[") {
            let path = stack
                .last()
                .map_or("MPD", |f| f.elem.path.as_str())
                .to_string();
            let cdata = sc.read_cdata(&path)?;
            if let Some(frame) = stack.last_mut() {
                frame.elem.text.push_str(cdata);
            }
        } else if sc.rest().starts_with("<?") {
            let path = stack
                .last()
                .map_or("prolog", |f| f.elem.path.as_str())
                .to_string();
            sc.skip_pi(&path)?;
        } else if sc.rest().starts_with("</") {
            if let Some(done) = sc.handle_close_tag(&mut stack)? {
                break done;
            }
        } else if sc.bytes[sc.pos] == b'<' {
            if let Some(done) = sc.handle_open_tag(&mut stack)? {
                break done;
            }
        } else {
            let text_start = sc.pos;
            while sc.pos < sc.bytes.len() && sc.bytes[sc.pos] != b'<' {
                sc.pos += 1;
            }
            let raw = &sc.input[text_start..sc.pos];
            if let Some(frame) = stack.last_mut() {
                let decoded =
                    unescape_xml(raw, &frame.elem.path, sc.base_offset + text_start as u64)?;
                frame.elem.text.push_str(&decoded);
            }
        }
    };

    sc.skip_epilog()?;
    Ok(root)
}

fn unescape_xml(input: &str, path: &str, offset: u64) -> Result<String> {
    if !input.contains('&') {
        return Ok(input.to_string());
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            return Err(xml_malformed(
                path,
                offset,
                "unterminated XML entity reference",
            ));
        };
        let entity = &after[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            s if s.starts_with("#x") || s.starts_with("#X") => {
                let code = u32::from_str_radix(&s[2..], 16).map_err(|_| {
                    xml_malformed(
                        path,
                        offset,
                        format!("invalid hex character reference `&{s};`"),
                    )
                })?;
                let ch = valid_xml_char(code).ok_or_else(|| {
                    xml_malformed(path, offset, format!("invalid Unicode scalar U+{code:X}"))
                })?;
                out.push(ch);
            }
            s if s.starts_with('#') => {
                let code = s[1..].parse::<u32>().map_err(|_| {
                    xml_malformed(
                        path,
                        offset,
                        format!("invalid decimal character reference `&{s};`"),
                    )
                })?;
                let ch = valid_xml_char(code).ok_or_else(|| {
                    xml_malformed(path, offset, format!("invalid Unicode scalar U+{code:X}"))
                })?;
                out.push(ch);
            }
            other => {
                return Err(xml_malformed(
                    path,
                    offset,
                    format!("unknown XML entity `&{other};`"),
                ));
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn valid_xml_char(code: u32) -> Option<char> {
    let ch = char::from_u32(code)?;
    match code {
        0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF => Some(ch),
        _ => None,
    }
}

fn is_xml_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

fn is_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b':'
}

fn is_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'-' | b'.')
}
