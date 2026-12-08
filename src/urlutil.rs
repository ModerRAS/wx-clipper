use std::net::{Ipv4Addr, Ipv6Addr};

use url::Url;

use crate::error::ClipError;

pub fn parse_article_url(raw: &str) -> Result<Url, ClipError> {
    let raw = raw.trim();
    let mut url = Url::parse(raw).map_err(|_| ClipError::BadUrl)?;
    if url.scheme() == "http" {
        url.set_scheme("https").map_err(|_| ClipError::BadUrl)?;
    }
    if url.scheme() != "https" {
        return Err(ClipError::BadUrl);
    }
    if is_wechat_article(&url) || is_wechat_topic(&url) || is_zhihu_column(&url) {
        Ok(url)
    } else {
        Err(ClipError::BadUrl)
    }
}

pub fn is_zhihu_column(url: &Url) -> bool {
    url.host_str() == Some("zhuanlan.zhihu.com") && zhihu_column_id(url).is_some()
}

pub fn is_zhihu_column_url(raw: &str) -> bool {
    parse_article_url(raw)
        .ok()
        .is_some_and(|url| is_zhihu_column(&url))
}

pub fn is_wechat_topic(url: &Url) -> bool {
    wechat_topic_name(url).is_some()
}

pub fn is_wechat_topic_url(raw: &str) -> bool {
    parse_article_url(raw)
        .ok()
        .is_some_and(|url| is_wechat_topic(&url))
}

fn wechat_topic_name(url: &Url) -> Option<String> {
    if url.host_str() != Some("mp.weixin.qq.com") {
        return None;
    }
    let path = url.path().trim_end_matches('/');
    if path != "/mp/appmsgtopic" {
        return None;
    }
    let topic = url
        .query_pairs()
        .find(|(name, _)| name == "topic")
        .map(|(_, value)| value.trim().to_string())?;
    if topic.is_empty() {
        None
    } else {
        Some(topic)
    }
}

pub fn is_zhihu_host(host: &str) -> bool {
    host == "zhuanlan.zhihu.com" || host == "www.zhihu.com" || host.ends_with(".zhihu.com")
}

fn is_wechat_article(url: &Url) -> bool {
    if url.host_str() != Some("mp.weixin.qq.com") {
        return false;
    }
    let path = url.path().trim_end_matches('/');
    let short = path
        .strip_prefix("/s/")
        .filter(|id| !id.is_empty() && !id.contains('/'));
    let query_article = path == "/s" && url.query().is_some();
    short.is_some() || query_article
}

fn zhihu_column_id(url: &Url) -> Option<String> {
    let path = url.path().trim_end_matches('/');
    let id = path.strip_prefix("/p/")?;
    if id.is_empty() || id.contains('/') {
        None
    } else {
        Some(id.to_string())
    }
}

pub fn canonical_article_url(url: &Url) -> String {
    if let Some(topic) = wechat_topic_name(url) {
        let mut out =
            Url::parse("https://mp.weixin.qq.com/mp/appmsgtopic").expect("canonical base");
        out.query_pairs_mut().append_pair("topic", &topic);
        return out.to_string();
    }
    if let Some(id) = zhihu_column_id(url) {
        if url.host_str() == Some("zhuanlan.zhihu.com") {
            return format!("https://zhuanlan.zhihu.com/p/{id}");
        }
    }
    let path = url.path().trim_end_matches('/');
    if let Some(id) = path.strip_prefix("/s/") {
        if !id.is_empty() && !id.contains('/') {
            return format!("https://mp.weixin.qq.com/s/{id}");
        }
    }
    let mut out = Url::parse("https://mp.weixin.qq.com/s").expect("canonical base");
    {
        let mut query = out.query_pairs_mut();
        for key in ["__biz", "mid", "idx", "sn"] {
            if let Some((_, value)) = url.query_pairs().find(|(name, _)| name == key) {
                query.append_pair(key, &value);
            }
        }
    }
    out.to_string()
}

pub fn article_key(url: &Url) -> String {
    if let Some(topic) = wechat_topic_name(url) {
        return format!("{:08x}", fnv1a(topic.as_bytes()));
    }
    if let Some(id) = zhihu_column_id(url) {
        if url.host_str() == Some("zhuanlan.zhihu.com") {
            return sanitize_id(&id);
        }
    }
    let path = url.path().trim_end_matches('/');
    if let Some(id) = path.strip_prefix("/s/") {
        if !id.is_empty() && !id.contains('/') {
            return sanitize_id(id);
        }
    }
    if let Some((_, sn)) = url.query_pairs().find(|(name, _)| name == "sn") {
        let sn = sanitize_id(&sn);
        if !sn.is_empty() {
            return sn;
        }
    }
    let mid = url
        .query_pairs()
        .find(|(name, _)| name == "mid")
        .map(|(_, value)| value.to_string())
        .unwrap_or_else(|| "article".into());
    let idx = url
        .query_pairs()
        .find(|(name, _)| name == "idx")
        .map(|(_, value)| value.to_string())
        .unwrap_or_else(|| "1".into());
    sanitize_id(&format!("{mid}-{idx}"))
}

pub fn slugify(title: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.chars().count() >= max_chars {
            break;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "untitled".into()
    } else {
        out
    }
}

fn fnv1a(bytes: &[u8]) -> u32 {
    let mut hash = 2_166_136_261u32;
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    hash
}

fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .take(32)
        .collect()
}

pub fn host_allowed(host: &str) -> bool {
    host == "mp.weixin.qq.com"
        || host == "mmbiz.qpic.cn"
        || host == "res.wx.qq.com"
        || host.ends_with(".qpic.cn")
        || host.ends_with(".qlogo.cn")
        || host.ends_with(".weixin.qq.com")
        || host.ends_with(".wx.qq.com")
}

pub fn is_public_media_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https") && host_is_public(&url)
}

pub fn media_redirect_allowed(url: &Url) -> bool {
    url.scheme() == "https" && host_is_public(url)
}

fn host_is_public(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.').to_ascii_lowercase();
            !host.is_empty()
                && host != "localhost"
                && !host.ends_with(".localhost")
                && !host.ends_with(".local")
        }
        Some(url::Host::Ipv4(ip)) => ipv4_is_public(ip),
        Some(url::Host::Ipv6(ip)) => ipv6_is_public(ip),
        None => false,
    }
}

fn ipv4_is_public(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let cgnat = octets[0] == 100 && (octets[1] & 0xc0) == 0x40;
    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_broadcast()
        && !ip.is_unspecified()
        && !ip.is_documentation()
        && !ip.is_multicast()
        && !cgnat
        && octets[0] != 0
}

fn ipv6_is_public(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4() {
        return ipv4_is_public(v4);
    }
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !ip.is_unicast_link_local()
        && !ip.is_unique_local()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_short_link_and_strips_tracking() {
        let url = parse_article_url("https://mp.weixin.qq.com/s/abc123?chksm=1&scene=4").unwrap();
        assert_eq!(
            canonical_article_url(&url),
            "https://mp.weixin.qq.com/s/abc123"
        );
        assert_eq!(article_key(&url), "abc123");
    }

    #[test]
    fn accepts_legacy_query_link() {
        let url = parse_article_url(
            "http://mp.weixin.qq.com/s?__biz=MzA&mid=10&idx=2&sn=snValue&scene=1",
        )
        .unwrap();
        assert!(canonical_article_url(&url).contains("sn=snValue"));
        assert!(canonical_article_url(&url).contains("mid=10"));
        assert!(!canonical_article_url(&url).contains("scene="));
        assert_eq!(article_key(&url), "snValue");
    }

    #[test]
    fn rejects_other_hosts() {
        assert!(parse_article_url("https://example.com/s/abc").is_err());
        assert!(parse_article_url("https://mp.weixin.qq.com/cgi-bin/home").is_err());
        assert!(parse_article_url("https://mp.weixin.qq.com/mp/appmsgtopic").is_err());
        assert!(parse_article_url("https://mp.weixin.qq.com/mp/appmsgtopic?topic=").is_err());
    }

    #[test]
    fn accepts_wechat_topic_and_strips_tracking() {
        let url = parse_article_url(
            "http://mp.weixin.qq.com/mp/appmsgtopic?from=2&topic=%E4%BA%8C%E6%AC%A1%E5%85%83%E8%A7%92%E8%89%B2%E8%AE%BE%E8%AE%A1&scene=1",
        )
        .unwrap();
        assert!(is_wechat_topic(&url));
        assert_eq!(
            canonical_article_url(&url),
            "https://mp.weixin.qq.com/mp/appmsgtopic?topic=%E4%BA%8C%E6%AC%A1%E5%85%83%E8%A7%92%E8%89%B2%E8%AE%BE%E8%AE%A1"
        );
        let again = parse_article_url(&canonical_article_url(&url)).unwrap();
        assert_eq!(article_key(&url), article_key(&again));
        assert_eq!(article_key(&url).len(), 8);
    }

    #[test]
    fn accepts_the_link_wechat_shares_for_a_topic() {
        let url = parse_article_url(
            "https://mp.weixin.qq.com/mp/appmsgtopic?from=2&topic=%E4%BA%8C%E6%AC%A1%E5%85%83%E8%A7%92%E8%89%B2%E8%AE%BE%E8%AE%A1&from_biz=3776106410&from_msgid=2247483699&from_itemidx=1&first_page_key=1796706112276&first_page_items=HGGoW3nZehA8wHe0CkHhjY-lmnsleW3Q2DYjSQNZHrhFjNHN4WcPIqak9uvRjT1F2v7NJqH1cyhk18PoVLDjUPb0IumkuhpRi6ELLoNhHeY&nettype=WIFI&version=1800504b&ascene=0&lang=zh_CN&devicetype=iOS26.5%20iPhone14,3&countrycode=CN&scene=1",
        )
        .unwrap();
        assert!(is_wechat_topic(&url));
        assert_eq!(
            canonical_article_url(&url),
            "https://mp.weixin.qq.com/mp/appmsgtopic?topic=%E4%BA%8C%E6%AC%A1%E5%85%83%E8%A7%92%E8%89%B2%E8%AE%BE%E8%AE%A1"
        );
        let again = parse_article_url(&canonical_article_url(&url)).unwrap();
        assert_eq!(article_key(&url), article_key(&again));
        assert_eq!(article_key(&url).len(), 8);
        assert!(!canonical_article_url(&url).contains("first_page_items"));
    }

    #[test]
    fn accepts_zhihu_column_and_strips_tracking() {
        let url =
            parse_article_url("http://zhuanlan.zhihu.com/p/2036046085232256716?utm_source=wechat")
                .unwrap();
        assert!(is_zhihu_column(&url));
        assert_eq!(
            canonical_article_url(&url),
            "https://zhuanlan.zhihu.com/p/2036046085232256716"
        );
        assert_eq!(article_key(&url), "2036046085232256716");
    }

    #[test]
    fn rejects_zhihu_questions_and_other_paths() {
        assert!(parse_article_url("https://www.zhihu.com/question/1").is_err());
        assert!(parse_article_url("https://www.zhihu.com/answer/1").is_err());
        assert!(parse_article_url("https://zhuanlan.zhihu.com/column/demo").is_err());
        assert!(parse_article_url("https://zhuanlan.zhihu.com/p/").is_err());
    }

    #[test]
    fn slug_keeps_chinese() {
        assert_eq!(slugify("Electron 要慌了？", 20), "Electron-要慌了");
    }

    #[test]
    fn public_media_urls_skip_local_networks() {
        assert!(is_public_media_url("https://example.com/a.png"));
        assert!(is_public_media_url("http://res.wx.qq.com/emoji.png"));
        assert!(!is_public_media_url("http://127.0.0.1/a.png"));
        assert!(!is_public_media_url("http://192.168.1.8/a.png"));
        assert!(!is_public_media_url("http://10.1.2.3/a.png"));
        assert!(!is_public_media_url("http://172.16.0.4/a.png"));
        assert!(!is_public_media_url("http://169.254.1.1/a.png"));
        assert!(!is_public_media_url("https://files.local/a.png"));
        assert!(!is_public_media_url("http://localhost/a.png"));
        assert!(!is_public_media_url("http://[::1]/a.png"));
        let redirected = Url::parse("http://cdn.example.com/a.png").unwrap();
        assert!(!media_redirect_allowed(&redirected));
        let https = Url::parse("https://cdn.example.com/a.png").unwrap();
        assert!(media_redirect_allowed(&https));
    }
}
