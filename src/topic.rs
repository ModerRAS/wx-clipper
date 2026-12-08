use std::collections::HashSet;

use chrono::{DateTime, FixedOffset, Utc};
use serde_json::Value;
use url::Url;

use crate::article::{
    escape_html, ext_for_kind, looks_blocked, normalize_img_url, Article, ImageAsset, MediaKind,
    ParseError,
};

const CST: i32 = 8 * 3600;

/// 话题分页一次给五篇，翻到这么多页还没完就先停下，避免一条链接跑太久。
pub const MAX_TOPIC_PAGES: usize = 100;

pub fn topic_has_body(html: &str) -> bool {
    html.contains("window.cgiData") && html.contains("topic_msgs")
}

/// 话题页第一屏的帖子，以及继续翻页要用的游标。
pub struct TopicDoc {
    name: String,
    item_count: Option<i64>,
    posts: Vec<Post>,
    paging: String,
    seen: HashSet<String>,
    truncated: bool,
}

struct Post {
    heading: String,
    text: String,
    meta: String,
    link: String,
    images: Vec<String>,
}

impl TopicDoc {
    pub fn paging(&self) -> Option<&str> {
        (!self.paging.is_empty()).then_some(self.paging.as_str())
    }

    pub fn mark_truncated(&mut self) {
        self.truncated = true;
    }

    pub fn post_count(&self) -> usize {
        self.posts.len()
    }

    /// 合并一页 topic_list 的结果，返回这页新增了几篇。
    pub fn add_json(&mut self, json: &str) -> Option<usize> {
        let root: Value = serde_json::from_str(json).ok()?;
        if !ret_ok(&root) {
            return None;
        }
        let added = root
            .get("topic_msgs")
            .and_then(Value::as_array)
            .map(|items| self.push_posts(items))
            .unwrap_or(0);
        self.paging = root
            .get("topic_paging")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        Some(added)
    }

    pub fn render(self, source_url: &str) -> Article {
        finish(self, source_url)
    }

    fn push_posts(&mut self, items: &[Value]) -> usize {
        let mut added = 0;
        for item in items {
            let Some(post) = post_from(item) else {
                continue;
            };
            if !post.link.is_empty() && !self.seen.insert(post.link.clone()) {
                continue;
            }
            self.posts.push(post);
            added += 1;
        }
        added
    }
}

pub fn topic_from_html(html: &str) -> Result<TopicDoc, ParseError> {
    if !topic_has_body(html) {
        if looks_blocked(html) {
            return Err(ParseError::Blocked);
        }
        return Err(ParseError::NoContent);
    }
    let root = parse_cgi_data(html).ok_or(ParseError::NoContent)?;
    let topic = root.get("topic");
    let mut doc = TopicDoc {
        name: topic
            .map(|item| text_field(item, "topic"))
            .unwrap_or_default(),
        item_count: topic
            .and_then(|item| int_field(item, "item_count"))
            .filter(|count| *count > 0),
        posts: Vec::new(),
        paging: String::new(),
        seen: HashSet::new(),
        truncated: false,
    };
    if let Some(items) = root.get("topic_msgs").and_then(Value::as_array) {
        doc.push_posts(items);
    }
    doc.paging = root
        .get("topic_paging")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if doc.posts.is_empty() {
        return Err(ParseError::NoContent);
    }
    Ok(doc)
}

fn ret_ok(root: &Value) -> bool {
    root.get("base_resp")
        .and_then(|body| body.get("ret"))
        .and_then(|ret| {
            ret.as_i64()
                .or_else(|| ret.as_str().and_then(|text| text.trim().parse().ok()))
        })
        == Some(0)
}

fn post_from(post: &Value) -> Option<Post> {
    let title = text_field(post, "title");
    let content = text_field(post, "content");
    let digest = text_field(post, "digest");
    let text = if !content.is_empty() { content } else { digest };
    let account = post
        .get("biz_info")
        .map(|info| text_field(info, "nick_name"))
        .unwrap_or_default();
    let link = clean_link(&str_field(post, "jump_url"));
    let images = picture_urls(post);
    if title.is_empty()
        && text.is_empty()
        && account.is_empty()
        && link.is_empty()
        && images.is_empty()
    {
        return None;
    }
    let time = post
        .get("send_time")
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

fn picture_urls(post: &Value) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(items) = post.get("picture_info").and_then(Value::as_array) {
        for item in items {
            let url = str_field(item, "cdn_url");
            if !url.is_empty() {
                urls.push(url);
            }
        }
    }
    if urls.is_empty() {
        let cover = post
            .get("cover_info")
            .map(|info| str_field(info, "url"))
            .unwrap_or_default();
        if !cover.is_empty() {
            urls.push(cover);
        }
    }
    urls
}

fn note_line(total: Option<i64>, saved: usize, truncated: bool) -> String {
    match total {
        Some(total) if total as usize > saved => {
            if truncated {
                format!("话题页标称 {total} 篇，这里保存了 {saved} 篇，分页没有取完。")
            } else {
                format!("话题页标称 {total} 篇，服务能翻到的 {saved} 篇都在这里。")
            }
        }
        _ => format!("共 {saved} 篇。"),
    }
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
    let note = note_line(doc.item_count, doc.posts.len(), doc.truncated);
    let mut gallery = Gallery::default();
    let mut markdown = String::new();
    let mut html = String::new();
    if !note.is_empty() {
        markdown.push_str(&note);
        markdown.push_str("\n\n");
        html.push_str("<p>");
        html.push_str(&escape_html(&note));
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
    let digest = note;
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
    if url.scheme() == "http" && url.set_scheme("https").is_err() {
        return String::new();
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

fn text_field(value: &Value, key: &str) -> String {
    let raw = value
        .get(key)
        .and_then(Value::as_str)
        .map(unescape)
        .unwrap_or_default();
    strip_tags(&raw).trim().to_string()
}

fn str_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(unescape)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn int_field(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(as_i64)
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

fn as_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

fn js_to_value(value: Js) -> Value {
    match value {
        Js::Null => Value::Null,
        Js::Bool(flag) => Value::Bool(flag),
        Js::Int(number) => Value::Number(number.into()),
        Js::Str(text) => Value::String(text),
        Js::Arr(items) => Value::Array(items.into_iter().map(js_to_value).collect()),
        Js::Obj(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, item)| (key, js_to_value(item)))
                .collect(),
        ),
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

fn parse_cgi_data(html: &str) -> Option<Value> {
    let marker = "window.cgiData";
    let mut from = 0;
    while let Some(rel) = html[from..].find(marker) {
        let at = from + rel + marker.len();
        let mut scan = Scan { html, index: at };
        scan.skip_ws();
        if scan.consume('=') {
            return scan.parse_expr().map(js_to_value);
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
  topic_paging: 'PAGE2',
};
</script>
"#;

    fn article_of(html: &str) -> Article {
        topic_from_html(html)
            .unwrap()
            .render("https://mp.weixin.qq.com/mp/appmsgtopic?topic=二次元角色设计")
    }

    #[test]
    fn parses_topic_page_into_posts() {
        let article = article_of(SAMPLE);
        assert_eq!(article.title, "二次元角色设计");
        assert_eq!(article.account, "微信话题");
        assert!(article.digest.contains("398"));
        assert!(article.body_markdown.contains("服务能翻到的 2 篇都在这里"));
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
            topic_from_html("<html>环境异常</html>"),
            Err(ParseError::Blocked)
        ));
        assert!(matches!(
            topic_from_html("<html></html>"),
            Err(ParseError::NoContent)
        ));
    }

    #[test]
    fn adds_posts_from_each_topic_list_page() {
        let mut doc = topic_from_html(SAMPLE).unwrap();
        assert_eq!(doc.post_count(), 2);
        assert_eq!(doc.paging(), Some("PAGE2"));
        let page = r#"{"base_resp":{"ret":0},"topic_msgs":[{"title":"新的一篇","content":"","digest":"新摘要","jump_url":"https://mp.weixin.qq.com/s?__biz=MzA=&mid=3&idx=1&sn=ghi","picture_info":[{"cdn_url":"https://mmbiz.qpic.cn/b.jpg?wx_fmt=jpeg"}],"send_time":"1796633536","biz_info":{"nick_name":"丙"},"cover_info":{"url":""}},{"title":"重复","content":"重复正文","jump_url":"https://mp.weixin.qq.com/s?__biz=MzA=&mid=1&idx=1&sn=abc","send_time":"1796633536","biz_info":{"nick_name":"丁"}}],"topic_paging":""}"#;
        assert_eq!(doc.add_json(page), Some(1));
        assert_eq!(doc.paging(), None);
        assert_eq!(doc.post_count(), 3);
        let article = doc.render("https://mp.weixin.qq.com/mp/appmsgtopic?topic=二次元角色设计");
        assert!(article.body_markdown.contains("## 新的一篇"));
        assert!(article.body_markdown.contains("丙 · 2026-12-07 16:52:16"));
        assert!(article.body_markdown.contains("新摘要"));
        assert!(!article.body_markdown.contains("## 重复"));
        assert_eq!(article.images.len(), 2);
        assert_eq!(article.images[1].relative_path, "images/img-002.jpg");
    }

    #[test]
    fn failed_topic_list_page_stops_pagination() {
        let mut doc = topic_from_html(SAMPLE).unwrap();
        assert_eq!(doc.add_json("not json"), None);
        assert_eq!(doc.add_json(r#"{"base_resp":{"ret":-1}}"#), None);
    }

    #[test]
    fn truncated_pagination_says_so() {
        let mut doc = topic_from_html(SAMPLE).unwrap();
        doc.mark_truncated();
        let article = doc.render("https://mp.weixin.qq.com/mp/appmsgtopic?topic=二次元角色设计");
        assert!(article.digest.contains("分页没有取完"));
    }

    #[test]
    fn parses_live_topic_page_when_fixture_set() {
        let Ok(path) = std::env::var("WXCLIP_TOPIC_FIXTURE") else {
            return;
        };
        let html = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{path}: {err}"));
        let article = topic_from_html(&html)
            .unwrap()
            .render("https://mp.weixin.qq.com/mp/appmsgtopic?topic=%E4%BA%8C%E6%AC%A1%E5%85%83%E8%A7%92%E8%89%B2%E8%AE%BE%E8%AE%A1");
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
