use chrono::{DateTime, FixedOffset, Utc};
use url::Url;

use crate::article::{
    escape_html, ext_for_kind, looks_blocked, normalize_img_url, Article, ImageAsset, MediaKind,
    ParseError,
};

const CST: i32 = 8 * 3600;

pub fn topic_has_body(html: &str) -> bool {
    html.contains("window.cgiData") && html.contains("topic_msgs")
}

pub fn parse_topic(html: &str, source_url: &str) -> Result<Article, ParseError> {
    if !topic_has_body(html) {
        if looks_blocked(html) {
            return Err(ParseError::Blocked);
        }
        return Err(ParseError::NoContent);
    }
    let data = parse_cgi_data(html).ok_or(ParseError::NoContent)?;
    let doc = topic_doc(&data).ok_or(ParseError::NoContent)?;
    if doc.posts.is_empty() {
        return Err(ParseError::NoContent);
    }
    Ok(finish(doc, source_url))
}

struct TopicDoc {
    name: String,
    item_count: Option<i64>,
    posts: Vec<Post>,
}

struct Post {
    heading: String,
    text: String,
    meta: String,
    link: String,
    images: Vec<String>,
}

fn topic_doc(root: &Js) -> Option<TopicDoc> {
    let topic = obj_get(root, "topic")?;
    let name = as_str(obj_get(topic, "topic").unwrap_or(&Js::Null));
    let Js::Arr(items) = obj_get(root, "topic_msgs")? else {
        return None;
    };
    let mut seen = std::collections::HashSet::new();
    let mut posts = Vec::new();
    for item in items {
        let Some(post) = post_from(item) else {
            continue;
        };
        if !post.link.is_empty() && !seen.insert(post.link.clone()) {
            continue;
        }
        posts.push(post);
    }
    Some(TopicDoc {
        name,
        item_count: obj_get(topic, "item_count")
            .and_then(as_i64)
            .filter(|count| *count > 0),
        posts,
    })
}

fn post_from(post: &Js) -> Option<Post> {
    let title = visible_text(obj_get(post, "title").unwrap_or(&Js::Null));
    let content = visible_text(obj_get(post, "content").unwrap_or(&Js::Null));
    let digest = visible_text(obj_get(post, "digest").unwrap_or(&Js::Null));
    let text = if !content.is_empty() { content } else { digest };
    let account = obj_get(post, "biz_info")
        .and_then(|info| obj_get(info, "nick_name"))
        .map(visible_text)
        .unwrap_or_default();
    let link = obj_get(post, "jump_url")
        .map(as_str)
        .map(|raw| clean_link(&raw))
        .unwrap_or_default();
    let images = picture_urls(post);
    if title.is_empty()
        && text.is_empty()
        && account.is_empty()
        && link.is_empty()
        && images.is_empty()
    {
        return None;
    }
    let time = obj_get(post, "send_time")
        .and_then(as_i64)
        .map(format_unix)
        .unwrap_or_default();
    let mut heading = title.clone();
    if heading.is_empty() {
        heading = text.clone();
    }
    if heading.is_empty() {
        heading = account.clone();
    }
    if heading.is_empty() {
        heading = "未命名".into();
    }
    let body = if text.is_empty() || text == heading {
        String::new()
    } else {
        text
    };
    Some(Post {
        heading,
        text: body,
        meta: meta_line(&account, &time),
        link,
        images,
    })
}

fn picture_urls(post: &Js) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(Js::Arr(items)) = obj_get(post, "picture_info") {
        for item in items {
            let url = obj_get(item, "cdn_url").map(as_str).unwrap_or_default();
            if !url.is_empty() {
                urls.push(url);
            }
        }
    }
    if urls.is_empty() {
        let cover = obj_get(post, "cover_info")
            .and_then(|info| obj_get(info, "url"))
            .map(as_str)
            .unwrap_or_default();
        if !cover.is_empty() {
            urls.push(cover);
        }
    }
    urls
}

fn meta_line(account: &str, time: &str) -> String {
    match (account.is_empty(), time.is_empty()) {
        (true, true) => String::new(),
        (false, true) => account.to_string(),
        (true, false) => time.to_string(),
        (false, false) => format!("{account} · {time}"),
    }
}

fn finish(doc: TopicDoc, source_url: &str) -> Article {
    let title = if doc.name.is_empty() {
        "未命名话题".into()
    } else {
        doc.name
    };
    let note = match doc.item_count {
        Some(total) if total > doc.posts.len() as i64 => Some(format!(
            "这个话题共 {total} 篇，这里保存的是页面首次返回的 {} 篇。",
            doc.posts.len()
        )),
        Some(total) => Some(format!("共 {total} 篇。")),
        None => None,
    };
    let mut gallery = Gallery::default();
    let mut markdown = String::new();
    let mut html = String::new();
    if let Some(note) = &note {
        markdown.push_str(note);
        markdown.push_str("\n\n");
        html.push_str("<p>");
        html.push_str(&escape_html(note));
        html.push_str("</p>");
    }
    for post in &doc.posts {
        markdown.push_str("## ");
        markdown.push_str(&escape_md(&post.heading));
        markdown.push_str("\n\n");
        html.push_str("<h2>");
        html.push_str(&escape_html(&post.heading));
        html.push_str("</h2>");
        if !post.meta.is_empty() {
            markdown.push_str(&escape_md(&post.meta));
            markdown.push_str("\n\n");
            html.push_str("<p>");
            html.push_str(&escape_html(&post.meta));
            html.push_str("</p>");
        }
        if !post.text.is_empty() {
            markdown.push_str(&escape_md(&post.text));
            markdown.push_str("\n\n");
            html.push_str("<p>");
            html.push_str(&escape_html(&post.text));
            html.push_str("</p>");
        }
        for raw in &post.images {
            let Some(path) = gallery.add(raw) else {
                continue;
            };
            markdown.push_str("![");
            markdown.push_str(&escape_md(&post.heading));
            markdown.push_str("](");
            markdown.push_str(&md_dest(&path));
            markdown.push_str(")\n\n");
            html.push_str("<p><img src=\"");
            html.push_str(&escape_html(&path));
            html.push_str("\" alt=\"");
            html.push_str(&escape_html(&post.heading));
            html.push_str("\"></p>");
        }
        if !post.link.is_empty() {
            markdown.push_str("[原文](");
            markdown.push_str(&md_dest(&post.link));
            markdown.push_str(")\n\n");
            html.push_str("<p><a href=\"");
            html.push_str(&escape_html(&post.link));
            html.push_str("\">原文</a></p>");
        }
    }
    let digest = note.unwrap_or_default();
    let cover = gallery
        .images
        .first()
        .map(|image| image.url.clone())
        .unwrap_or_default();
    Article {
        title,
        account: "微信话题".into(),
        author: String::new(),
        published_display: String::new(),
        published_cst: None,
        digest,
        cover,
        source_url: source_url.to_string(),
        body_markdown: markdown,
        body_html: html,
        images: gallery.images,
    }
}

#[derive(Default)]
struct Gallery {
    images: Vec<ImageAsset>,
}

impl Gallery {
    fn add(&mut self, raw: &str) -> Option<String> {
        let url = normalize_img_url(raw)?;
        if let Some(existing) = self.images.iter().find(|item| item.url == url) {
            return Some(existing.relative_path.clone());
        }
        if !crate::urlutil::is_public_media_url(&url) {
            return None;
        }
        let index = self.images.len() + 1;
        let relative_path = format!(
            "images/img-{index:03}.{}",
            ext_for_kind(MediaKind::Image, &url)
        );
        self.images.push(ImageAsset {
            url,
            relative_path: relative_path.clone(),
            kind: MediaKind::Image,
        });
        Some(relative_path)
    }
}

fn format_unix(ts: i64) -> String {
    DateTime::<Utc>::from_timestamp(ts, 0)
        .map(|ts| ts.with_timezone(&FixedOffset::east_opt(CST).expect("cst")))
        .map(|ts| ts.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

fn clean_link(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw.trim()) else {
        return String::new();
    };
    if url.scheme() == "http" {
        if url.set_scheme("https").is_err() {
            return String::new();
        }
    }
    if url.scheme() != "https" {
        return String::new();
    }
    url.set_fragment(None);
    if !crate::urlutil::is_public_media_url(url.as_str()) {
        return String::new();
    }
    url.to_string()
}

fn as_str(value: &Js) -> String {
    match value {
        Js::Str(text) => unescape(text).trim().to_string(),
        _ => String::new(),
    }
}

fn visible_text(value: &Js) -> String {
    strip_tags(&as_str(value))
}

fn strip_tags(value: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in value.chars() {
        if ch == '<' {
            in_tag = true;
            continue;
        }
        if in_tag {
            if ch == '>' {
                in_tag = false;
            }
            continue;
        }
        out.push(ch);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn as_i64(value: &Js) -> Option<i64> {
    match value {
        Js::Int(number) => Some(*number),
        Js::Str(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn obj_get<'a>(value: &'a Js, key: &str) -> Option<&'a Js> {
    match value {
        Js::Obj(fields) => fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, item)| item),
        _ => None,
    }
}

fn unescape(raw: &str) -> String {
    raw.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn escape_md(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        match ch {
            '\\' | '`' | '*' | '_' | '[' | ']' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn md_dest(url: &str) -> String {
    url.replace(' ', "%20")
        .replace('(', "%28")
        .replace(')', "%29")
}

enum Js {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Arr(Vec<Js>),
    Obj(Vec<(String, Js)>),
}

struct Scan<'a> {
    html: &'a str,
    index: usize,
}

fn parse_cgi_data(html: &str) -> Option<Js> {
    let marker = "window.cgiData";
    let mut from = 0;
    while let Some(rel) = html[from..].find(marker) {
        let at = from + rel + marker.len();
        let mut scan = Scan { html, index: at };
        scan.skip_ws();
        if scan.consume('=') {
            return scan.parse_expr();
        }
        from = at;
    }
    None
}

impl Scan<'_> {
    fn rest(&self) -> &str {
        &self.html[self.index..]
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.rest().chars().next()?;
        self.index += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while self.rest().starts_with(|ch: char| ch.is_whitespace()) {
            self.bump();
        }
    }

    fn consume(&mut self, expected: char) -> bool {
        if self.rest().starts_with(expected) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn parse_expr(&mut self) -> Option<Js> {
        let mut value = self.parse_primary()?;
        loop {
            self.skip_ws();
            if self.rest().starts_with("==") {
                self.index += 2;
                self.skip_ws();
                let right = self.parse_primary()?;
                value = Js::Bool(js_eq(&value, &right));
            } else if self.rest().starts_with("!=") {
                self.index += 2;
                self.skip_ws();
                let right = self.parse_primary()?;
                value = Js::Bool(!js_eq(&value, &right));
            } else if self.rest().starts_with('*') {
                self.index += 1;
                self.skip_ws();
                let right = self.parse_primary()?;
                value = js_mul(value, right)?;
            } else {
                break;
            }
        }
        Some(value)
    }

    fn parse_primary(&mut self) -> Option<Js> {
        self.skip_ws();
        let rest = self.rest();
        if rest.starts_with('{') {
            return self.parse_object();
        }
        if rest.starts_with('[') {
            return self.parse_array();
        }
        if rest.starts_with('\'') || rest.starts_with('"') {
            let quote = rest.chars().next()?;
            self.bump();
            return Some(Js::Str(self.parse_string(quote)?));
        }
        if rest.starts_with("true") && !ident_continues(rest, 4) {
            self.index += 4;
            return Some(Js::Bool(true));
        }
        if rest.starts_with("false") && !ident_continues(rest, 5) {
            self.index += 5;
            return Some(Js::Bool(false));
        }
        if rest.starts_with("null") && !ident_continues(rest, 4) {
            self.index += 4;
            return Some(Js::Null);
        }
        self.parse_number()
    }

    fn parse_object(&mut self) -> Option<Js> {
        if !self.consume('{') {
            return None;
        }
        let mut fields = Vec::new();
        loop {
            self.skip_ws();
            if self.consume('}') {
                break;
            }
            let key = self.parse_key()?;
            self.skip_ws();
            if !self.consume(':') {
                return None;
            }
            fields.push((key, self.parse_expr()?));
            self.skip_ws();
            if self.consume(',') {
                continue;
            }
            self.skip_ws();
            if self.consume('}') {
                break;
            }
            return None;
        }
        Some(Js::Obj(fields))
    }

    fn parse_array(&mut self) -> Option<Js> {
        if !self.consume('[') {
            return None;
        }
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.consume(']') {
                break;
            }
            items.push(self.parse_expr()?);
            self.skip_ws();
            if self.consume(',') {
                continue;
            }
            self.skip_ws();
            if self.consume(']') {
                break;
            }
            return None;
        }
        Some(Js::Arr(items))
    }

    fn parse_key(&mut self) -> Option<String> {
        self.skip_ws();
        let rest = self.rest();
        if rest.starts_with('\'') || rest.starts_with('"') {
            let quote = rest.chars().next()?;
            self.bump();
            return self.parse_string(quote);
        }
        self.parse_ident()
    }

    fn parse_ident(&mut self) -> Option<String> {
        let mut ident = String::new();
        for ch in self.rest().chars() {
            if ident.is_empty() && !(ch.is_ascii_alphabetic() || ch == '_' || ch == '$') {
                return None;
            }
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' {
                ident.push(ch);
            } else {
                break;
            }
        }
        if ident.is_empty() {
            return None;
        }
        self.index += ident.len();
        Some(ident)
    }

    fn parse_number(&mut self) -> Option<Js> {
        let rest = self.rest();
        let bytes = rest.as_bytes();
        let mut len = 0;
        if bytes.first() == Some(&b'-') {
            len = 1;
        }
        let digits_at = len;
        while len < bytes.len() && bytes[len].is_ascii_digit() {
            len += 1;
        }
        if len == digits_at {
            return None;
        }
        let text = &rest[..len];
        let value = if let Ok(number) = text.parse::<i64>() {
            Js::Int(number)
        } else {
            Js::Str(text.to_string())
        };
        self.index += len;
        Some(value)
    }

    fn parse_string(&mut self, quote: char) -> Option<String> {
        let mut out = String::new();
        loop {
            let ch = self.bump()?;
            if ch == '\\' {
                let escaped = self.bump()?;
                match escaped {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' | '\'' | '"' | '/' => out.push(escaped),
                    'x' => {
                        let hex = format!("{}{}", self.bump()?, self.bump()?);
                        let code = u8::from_str_radix(&hex, 16).ok()?;
                        out.push(code as char);
                    }
                    'u' => {
                        let mut hex = String::new();
                        for _ in 0..4 {
                            hex.push(self.bump()?);
                        }
                        let code = u32::from_str_radix(&hex, 16).ok()?;
                        out.push(char::from_u32(code)?);
                    }
                    other => out.push(other),
                }
            } else if ch == quote {
                return Some(out);
            } else {
                out.push(ch);
            }
        }
    }
}

fn ident_continues(rest: &str, at: usize) -> bool {
    rest.as_bytes()
        .get(at)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'$')
}

fn js_eq(left: &Js, right: &Js) -> bool {
    match (left, right) {
        (Js::Str(left), Js::Str(right)) => left == right,
        (Js::Int(left), Js::Int(right)) => left == right,
        (Js::Bool(left), Js::Bool(right)) => left == right,
        (Js::Null, Js::Null) => true,
        (Js::Int(left), Js::Str(right)) => right.parse::<i64>().ok() == Some(*left),
        (Js::Str(left), Js::Int(right)) => left.parse::<i64>().ok() == Some(*right),
        _ => false,
    }
}

fn js_mul(left: Js, right: Js) -> Option<Js> {
    let product = js_number(&left)? * js_number(&right)?;
    if product.fract() == 0.0 && product.abs() < i64::MAX as f64 {
        Some(Js::Int(product as i64))
    } else {
        None
    }
}

fn js_number(value: &Js) -> Option<f64> {
    match value {
        Js::Int(number) => Some(*number as f64),
        Js::Str(text) => text.parse().ok(),
        Js::Bool(true) => Some(1.0),
        Js::Bool(false) | Js::Null => Some(0.0),
        Js::Arr(_) | Js::Obj(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
<script>
window.cgiData = {
  topic: {
    topic: '二次元角色设计',
    is_hot_topic: 'false' == 'true',
    read_count: '150531' * 1,
    item_count: '398' * 1,
    special_event: {},
  },
  topic_msgs: [
    {
      title: '今日份图集',
      digest: '',
      content: '正文一句',
      jump_url: 'https://mp.weixin.qq.com/s?__biz=MzA=\x26amp;mid=1\x26amp;idx=1\x26amp;sn=abc#rd',
      cover_info: { url: 'http://mmbiz.qpic.cn/cover.jpg' },
      picture_info: [
        { cdn_url: 'https://mmbiz.qpic.cn/a.jpg?wx_fmt=jpeg', width: '100' * 1 },
      ],
      send_time: '1796633536' * 1,
      biz_info: { nick_name: '空耳回廊' },
      comment_info: { elected_comment: [{ content: 'a {b} c\'d' }] },
    },
    {
      title: '<a class="wx_topic_link" data-topic="1">#角色灵感</a>',
      content: '',
      digest: '只有摘要',
      jump_url: 'http://mp.weixin.qq.com/s?__biz=MzA&mid=2&idx=1&sn=def',
      picture_info: [],
      send_time: '1700000000' * 1,
      biz_info: { nick_name: '乙' },
      cover_info: { url: '' },
    },
  ],
};
</script>
"#;

    #[test]
    fn parses_topic_page_into_posts() {
        let article = parse_topic(
            SAMPLE,
            "https://mp.weixin.qq.com/mp/appmsgtopic?topic=二次元角色设计",
        )
        .unwrap();
        assert_eq!(article.title, "二次元角色设计");
        assert_eq!(article.account, "微信话题");
        assert!(article.digest.contains("共 398 篇"));
        assert!(article
            .body_markdown
            .contains("这里保存的是页面首次返回的 2 篇"));
        assert!(article.body_markdown.contains("## 今日份图集"));
        assert!(article
            .body_markdown
            .contains("空耳回廊 · 2026-12-07 16:52:16"));
        assert!(article.body_markdown.contains("正文一句"));
        assert!(article
            .body_markdown
            .contains("[原文](https://mp.weixin.qq.com/s?__biz=MzA=&mid=1&idx=1&sn=abc)"));
        assert!(article.body_markdown.contains("## #角色灵感"));
        assert!(article.body_markdown.contains("只有摘要"));
        assert!(!article.body_markdown.contains("wx_topic_link"));
        assert!(article
            .body_markdown
            .contains("[原文](https://mp.weixin.qq.com/s?__biz=MzA&mid=2&idx=1&sn=def)"));
        assert!(!article.body_markdown.contains("a {b}"));
        assert_eq!(article.images.len(), 1);
        assert_eq!(article.images[0].relative_path, "images/img-001.jpg");
        assert!(article.body_html.contains("<h2>今日份图集</h2>"));
    }

    #[test]
    fn missing_topic_data_is_empty_or_blocked() {
        assert!(matches!(
            parse_topic(
                "<html>环境异常</html>",
                "https://mp.weixin.qq.com/mp/appmsgtopic?topic=a"
            ),
            Err(ParseError::Blocked)
        ));
        assert!(matches!(
            parse_topic(
                "<html></html>",
                "https://mp.weixin.qq.com/mp/appmsgtopic?topic=a"
            ),
            Err(ParseError::NoContent)
        ));
    }

    #[test]
    fn parses_live_topic_page_when_fixture_set() {
        let Ok(path) = std::env::var("WXCLIP_TOPIC_FIXTURE") else {
            return;
        };
        let html = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{path}: {err}"));
        let article = parse_topic(
            &html,
            "https://mp.weixin.qq.com/mp/appmsgtopic?topic=%E4%BA%8C%E6%AC%A1%E5%85%83%E8%A7%92%E8%89%B2%E8%AE%BE%E8%AE%A1",
        )
        .unwrap();
        assert_eq!(article.title, "二次元角色设计");
        assert!(article.digest.contains("398"));
        assert!(article
            .body_markdown
            .contains("[原文](https://mp.weixin.qq.com/s?"));
        assert!(article.body_markdown.contains("&mid="));
        assert!(!article.body_markdown.contains("wx_topic_link"));
        assert!(!article.body_markdown.contains("\\x26"));
        assert!(!article.images.is_empty());
    }
}
