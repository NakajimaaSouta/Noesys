//! Just enough XML to read the parts of a .docx: elements in order, with names
//! without their namespace. It never fails: from damaged XML it returns less.
//! There are no entities of the file's own, so none can grow without end.

use std::borrow::Cow;

#[derive(Debug, PartialEq)]
pub enum Xml<'a> {
    /// The name and the attributes, for `attr`. `<a/>` is an Open and a Close.
    Open(&'a str, &'a str),
    Close(&'a str),
    Text(Cow<'a, str>),
}

pub struct XmlReader<'a> {
    rest: &'a str,
    /// The `/` of the `<a/>` just returned.
    close: Option<&'a str>,
}

impl<'a> XmlReader<'a> {
    pub fn new(xml: &'a str) -> Self {
        XmlReader { rest: xml, close: None }
    }

    /// What comes before `end`, and go on behind it.
    fn until(&mut self, end: &str) -> &'a str {
        let (part, rest) = self.rest.split_once(end).unwrap_or((self.rest, ""));
        self.rest = rest;
        part
    }
}

impl<'a> Iterator for XmlReader<'a> {
    type Item = Xml<'a>;

    fn next(&mut self) -> Option<Xml<'a>> {
        if let Some(name) = self.close.take() {
            return Some(Xml::Close(name));
        }
        loop {
            if self.rest.is_empty() {
                return None;
            }
            let Some(tag) = self.rest.strip_prefix('<') else {
                let (text, rest) = self.rest.split_at(self.rest.find('<').unwrap_or(self.rest.len()));
                self.rest = rest;
                return Some(Xml::Text(unescape(text)));
            };
            self.rest = tag;
            if tag.starts_with("!--") {
                self.until("-->");
            } else if let Some(data) = tag.strip_prefix("![CDATA[") {
                self.rest = data;
                return Some(Xml::Text(Cow::Borrowed(self.until("]]>"))));
            } else if tag.starts_with(['!', '?']) {
                self.until(">");
            } else if tag.starts_with('/') {
                return Some(Xml::Close(local(self.until(">")[1..].trim())));
            } else {
                let end = tag_end(tag);
                self.rest = tag.get(end + 1..).unwrap_or("");
                let inside = &tag[..end];
                let (inside, closed) = inside.strip_suffix('/').map_or((inside, false), |i| (i, true));
                let (name, attrs) = inside.split_once(|c: char| c.is_ascii_whitespace()).unwrap_or((inside, ""));
                self.close = closed.then_some(local(name));
                return Some(Xml::Open(local(name), attrs));
            }
        }
    }
}

/// `w:p` → `p`
fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// Where the tag's `>` is; one between quotes doesn't count.
fn tag_end(tag: &str) -> usize {
    let mut quote = None;
    for (i, b) in tag.bytes().enumerate() {
        match (quote, b) {
            (None, b'>') => return i,
            (None, b'"' | b'\'') => quote = Some(b),
            (Some(q), b) if q == b => quote = None,
            _ => {}
        }
    }
    tag.len()
}

/// The attribute with this name, whatever its namespace.
pub fn attr(attrs: &str, name: &str) -> Option<String> {
    let mut rest = attrs;
    loop {
        let (key, after) = rest.split_once('=')?;
        let after = after.trim_start();
        let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (value, next) = after[1..].split_once(quote)?;
        if local(key.trim()) == name {
            return Some(unescape(value).into_owned());
        }
        rest = next;
    }
}

fn unescape(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let entity = rest.as_bytes().iter().take(12).position(|b| *b == b';').map(|end| &rest[1..end]);
        let c = entity.and_then(|e| match e {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => {
                let n = e.strip_prefix('#')?;
                n.strip_prefix(['x', 'X']).map_or_else(|| n.parse().ok(), |h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32)
            }
        });
        match (c, entity) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e.len() + 2..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_attributes_and_text() {
        let events: Vec<Xml> = XmlReader::new("<?xml version='1.0'?><!DOCTYPE x><a:p  w:id=\"1>2\" b = '&quot;x'><!-- <no> --><br/>x &lt;&#65;&#x42; &no; & é</a:p><![CDATA[<raw&amp;>]]>").collect();
        assert_eq!(events, [
            Xml::Open("p", " w:id=\"1>2\" b = '&quot;x'"), Xml::Open("br", ""), Xml::Close("br"),
            Xml::Text("x <AB &no; & é".into()), Xml::Close("p"), Xml::Text("<raw&amp;>".into()),
        ]);
        let attrs = " w:id=\"1>2\" b = '&quot;x'";
        assert_eq!((attr(attrs, "id").as_deref(), attr(attrs, "b").as_deref(), attr(attrs, "d")), (Some("1>2"), Some("\"x"), None));
    }

    #[test]
    fn damaged_xml_ends_without_a_crash() {
        let xml = "<?x?><w:p a='1'>é&amp;<b/><!-- c --></w:p><![CDATA[x]]>";
        for end in (0..=xml.len()).filter(|e| xml.is_char_boundary(*e)) {
            for start in (0..=end).filter(|s| xml.is_char_boundary(*s)) {
                for e in XmlReader::new(&xml[start..end]) {
                    if let Xml::Open(_, a) = e {
                        attr(a, "z");
                    }
                }
            }
        }
        assert_eq!(XmlReader::new("<").count() + XmlReader::new("</").count() + XmlReader::new("<//>").count(), 3);
    }
}
