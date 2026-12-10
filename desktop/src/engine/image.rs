//! Image extraction and conversion. Site parsers take response bodies for offline testing.

use std::{fs, io::Cursor, sync::LazyLock, thread};

use ::image::ImageFormat;
use regex::Regex;
use reqwest::{blocking::Client, header};
use serde_json::Value;
use url::Url;

use super::{
    EngineRequest, MEDIA_MAX, RequestAuth, Result, Transfer, connector::host_allowed_str, cookies,
    get_with_auth, http_client_no_redirect, publish, read_text, resolve, start_job, web_url,
    with_extension, with_suffix,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageItem {
    pub url: String,
    pub title: String,
    pub ext: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageCollection {
    pub title: String,
    pub uploader: String,
    pub items: Vec<ImageItem>,
}

pub fn is_image_url(url: &str) -> bool {
    let Ok(url) = web_url(url) else { return false };
    direct_image(&url)
        || pinterest(&url)
        || (site(&url, "reddit.com") && url.path().starts_with("/gallery/"))
}

/// A picture file or a picture host's link, not a page around it.
pub fn is_direct_image_url(url: &str) -> bool {
    web_url(url).is_ok_and(|u| direct_image(&u))
}

pub fn is_natively_covered(url: &str) -> bool {
    let Ok(url) = web_url(url) else { return false };
    direct_image(&url)
        || pinterest(&url)
        || reddit_post(&url)
        || twitter_status(&url).is_some()
        || bluesky_post(&url).is_some()
        || instagram_shortcode(&url).is_some()
}

fn site(url: &Url, domain: &str) -> bool {
    url.host_str().is_some_and(|host| host_allowed_str(host, &[domain]))
}

fn pinterest(url: &Url) -> bool {
    site(url, "pin.it") || (site(url, "pinterest.com") && url.path().starts_with("/pin/"))
}

fn reddit_post(url: &Url) -> bool {
    site(url, "reddit.com") && (url.path().contains("/comments/") || url.path().starts_with("/gallery/"))
}

fn twitter_status(url: &Url) -> Option<&str> {
    if !site(url, "x.com") && !site(url, "twitter.com") {
        return None;
    }
    let parts: Vec<_> = url.path().split('/').collect();
    parts.windows(2).find_map(|pair| {
        let id = pair[1];
        (pair[0] == "status" && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            .then_some(id)
    })
}

fn bluesky_post(url: &Url) -> Option<(&str, &str)> {
    if site(url, "bsky.app")
        && let ["profile", actor, "post", id] = url.path().trim_matches('/').split('/').collect::<Vec<_>>()[..]
        && !actor.is_empty() && !id.is_empty()
    {
        return Some((actor, id));
    }
    None
}

fn direct_image(url: &Url) -> bool {
    image_ext(url.path()).is_some()
        || matches!(
            url.host_str(),
            Some("i.redd.it" | "pbs.twimg.com" | "i.pinimg.com")
        )
}

fn image_ext(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => Some("jpg"),
        "png" => Some("png"),
        "webp" => Some("webp"),
        "gif" => Some("gif"),
        "bmp" => Some("bmp"),
        "tiff" | "tif" => Some("tiff"),
        _ => None,
    }
}

pub(super) fn image_item(url: Url, title: &str) -> ImageItem {
    let ext = image_ext(url.path())
        .or_else(|| {
            url.query_pairs()
                .find(|(key, _)| key == "format")
                .and_then(|(_, value)| image_ext(&format!(".{value}")))
        })
        .unwrap_or("jpg");
    ImageItem {
        url: url.into(),
        title: title.into(),
        ext: ext.into(),
        width: None,
        height: None,
    }
}

fn single(url: Url, title: String, uploader: String) -> ImageCollection {
    let item = image_item(url, &title);
    ImageCollection {
        title,
        uploader,
        items: vec![item],
    }
}

pub(super) fn path_title(url: &Url) -> String {
    let filename = url
        .path()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let filename = super::direct::percent_decoded(filename);
    let title = if image_ext(&filename).is_some() {
        filename
            .rsplit_once('.')
            .map_or(filename.as_str(), |(stem, _)| stem)
    } else {
        &filename
    };
    if title.is_empty() {
        "image".into()
    } else {
        title.into()
    }
}

#[cfg(test)]
pub fn extract(url: &str, ip_version: &str) -> std::result::Result<ImageCollection, String> {
    extract_with_auth(url, ip_version, &RequestAuth::default())
}

pub fn extract_with_auth(
    url: &str,
    ip_version: &str,
    auth: &RequestAuth,
) -> std::result::Result<ImageCollection, String> {
    let client = http_client_no_redirect(30, ip_version)?;
    extract_using(&client, url, auth).map_err(|e| e.to_string())
}

fn extract_using(client: &Client, url: &str, auth: &RequestAuth) -> Result<ImageCollection> {
    let mut url = web_url(url)?;
    if direct_image(&url) {
        let title = path_title(&url);
        return Ok(single(url, title, String::new()));
    }
    if let Some(shortcode) = instagram_shortcode(&url) {
        return extract_instagram(client, &url, &shortcode, auth);
    }
    if reddit_post(&url) {
        if let Some(id) = url
            .path()
            .strip_prefix("/gallery/")
            .and_then(|path| path.split('/').next())
        {
            url = web_url(&format!("https://www.reddit.com/comments/{id}.json"))?;
        } else {
            let path = url.path().trim_end_matches('/');
            if !path.ends_with(".json") {
                url.set_path(&format!("{path}.json"));
            }
        }
        url.set_fragment(None);
        url.set_query(Some("raw_json=1"));
        let body = read_text(get_with_auth(client, &url, auth)?)?;
        return Ok(parse_reddit_json(&body)?);
    }
    if let Some(id) = twitter_status(&url) {
        let body = read_text(get_with_auth(
            client,
            &web_url(&format!("https://api.fxtwitter.com/status/{id}"))?,
            auth,
        )?)?;
        return Ok(parse_fxtwitter_json(&body)?);
    }
    if let Some((actor, id)) = bluesky_post(&url) {
        let actor = super::direct::percent_decoded(actor);
        let id = super::direct::percent_decoded(id);
        let uri = format!("at://{actor}/app.bsky.feed.post/{id}");
        let mut api = web_url("https://public.api.bsky.app/xrpc/app.bsky.feed.getPostThread")?;
        api.query_pairs_mut().append_pair("uri", &uri);
        let body = read_text(get_with_auth(client, &api, auth)?)?;
        return Ok(parse_bluesky_json(&body)?);
    }
    let pin = pinterest(&url);
    let response = get_with_auth(client, &url, auth)?;
    let final_url = response.url().clone();
    if let Some(subtype) = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .and_then(|mime| mime.strip_prefix("image/").map(str::to_owned))
    {
        let title = path_title(&final_url);
        let mut collection = single(final_url, title, String::new());
        collection.items[0].ext = match subtype.as_str() {
            "jpeg" => "jpg".into(),
            "svg+xml" => "svg".into(),
            _ => subtype,
        };
        return Ok(collection);
    }
    let body = read_text(response)?;
    if pin || pinterest(&final_url) {
        Ok(parse_pinterest_html(final_url.as_str(), &body)?)
    } else {
        Ok(parse_og_image_html(final_url.as_str(), &body)?)
    }
}

const INSTAGRAM: &str = "https://www.instagram.com/";

pub fn is_instagram_post(url: &str) -> bool {
    web_url(url).is_ok_and(|url| instagram_shortcode(&url).is_some())
}

pub fn instagram_shortcode(url: &Url) -> Option<String> {
    if !super::is_web(url) || !site(url, "instagram.com") {
        return None;
    }
    let mut parts = url
        .path()
        .strip_prefix('/')?
        .trim_end_matches('/')
        .split('/');
    if !matches!(parts.next()?, "p" | "reel" | "tv") {
        return None;
    }
    let code = parts.next()?;
    (parts.next().is_none() && shortcode_to_media_id(code).is_some()).then(|| code.to_owned())
}

pub fn shortcode_to_media_id(shortcode: &str) -> Option<u128> {
    if shortcode.is_empty() {
        return None;
    }
    shortcode.bytes().try_fold(0u128, |id, byte| {
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        id.checked_mul(64)?.checked_add(u128::from(digit))
    })
}

pub fn instagram_auth(cookies_from: &str) -> RequestAuth {
    let domains = vec!["instagram.com".into()];
    let mut auth = RequestAuth::for_domains(
        domains.clone(),
        Default::default(),
        cookies::load_browser_cookies(cookies_from, INSTAGRAM),
    );
    auth.merge(RequestAuth::for_domains(
        domains,
        Default::default(),
        cookies::load_site_cookies("instagram"),
    ));
    cookies::retain_scoped(&mut auth.cookies, &auth.allowed_domains);
    auth
}

fn extract_instagram(
    client: &Client,
    url: &Url,
    code: &str,
    auth: &RequestAuth,
) -> Result<ImageCollection> {
    let home = web_url(INSTAGRAM)?;
    let mut instagram_error = None;
    if cookies::cookie_header_for_url(
        &auth.cookies,
        &home,
        &auth.allowed_domains,
        cookies::now_unix(),
    )
    .is_some()
    {
        let mut api_auth = auth.clone();
        let mut headers = std::collections::HashMap::from([
            ("X-IG-App-ID".into(), "936619743392459".into()),
            ("Referer".into(), INSTAGRAM.into()),
        ]);
        if let Some(csrf) = auth.cookie_value(&home, "csrftoken") {
            headers.insert("X-CSRFToken".into(), csrf);
        }
        api_auth.merge(RequestAuth::for_domains(
            vec!["instagram.com".into()],
            headers,
            Vec::new(),
        ));
        let id = shortcode_to_media_id(code).ok_or("invalid Instagram shortcode")?;
        let api = home.join(&format!("api/v1/media/{id}/info/"))?;
        let mut graphql = home.join("graphql/query")?;
        graphql
            .query_pairs_mut()
            .append_pair("doc_id", "8845758582119845")
            .append_pair(
                "variables",
                &serde_json::json!({"shortcode": code}).to_string(),
            );
        let parsers = [parse_instagram_api_json, parse_instagram_graphql_json];
        for (endpoint, parse) in [api, graphql].into_iter().zip(parsers) {
            match get_with_auth(client, &endpoint, &api_auth)
                .and_then(|response| Ok(parse(&read_text(response)?)?))
            {
                Ok(result) => return Ok(result),
                Err(err) if err.to_string() == "video post" => return Err(err),
                Err(err) if super::connector::is_auth_error(&err.to_string()) => {
                    instagram_error = Some(err)
                }
                Err(_) => {}
            }
        }
    }

    let embed = home.join(&format!("p/{code}/embed/captioned/"))?;
    match get_with_auth(client, &embed, auth).and_then(|response| {
        let final_url = response.url().clone();
        Ok(parse_instagram_embed_html(
            final_url.as_str(),
            &read_text(response)?,
        )?)
    }) {
        Ok(result) => return Ok(result),
        Err(err) if err.to_string() == "video post" => return Err(err),
        Err(err) if super::connector::is_auth_error(&err.to_string()) => {
            instagram_error = Some(err)
        }
        Err(_) => {}
    }
    let fallback = get_with_auth(client, url, auth).and_then(|response| {
        let final_url = response.url().clone();
        if final_url.path().starts_with("/accounts/login") {
            return Err("Instagram login required".into());
        }
        let page = read_text(response)?;
        if meta(&page).iter().any(|(name, _)| {
            matches!(
                name.as_str(),
                "og:video" | "og:video:url" | "og:video:secure_url"
            )
        }) {
            return Err("video post".into());
        }
        Ok(parse_og_image_html(final_url.as_str(), &page)?)
    });
    match fallback {
        Err(err) if err.to_string() == "video post" => Err(err),
        Err(err) => Err(instagram_error.unwrap_or(err)),
        result => result,
    }
}

pub fn parse_instagram_api_json(body: &str) -> std::result::Result<ImageCollection, String> {
    let value = read_json(body)?;
    let media = value["items"]
        .get(0)
        .ok_or("Instagram API returned no media")?;
    instagram_collection(media)
}

pub fn parse_instagram_graphql_json(body: &str) -> std::result::Result<ImageCollection, String> {
    let value = read_json(body)?;
    let data = value.get("data").unwrap_or(&value);
    let media = data
        .get("shortcode_media")
        .filter(|media| !media.is_null())
        .or_else(|| data.get("xdt_shortcode_media"))
        .ok_or("Instagram GraphQL returned no media")?;
    instagram_collection(media)
}

fn instagram_collection(media: &Value) -> std::result::Result<ImageCollection, String> {
    let username = text(&media["user"], &["username"]);
    let username = if username.is_empty() {
        text(&media["owner"], &["username"])
    } else {
        username
    };
    let caption = text(&media["caption"], &["text"]);
    let caption = if caption.is_empty() {
        text(
            &media["edge_media_to_caption"]["edges"][0]["node"],
            &["text"],
        )
    } else {
        caption
    };
    let caption = if caption.is_empty() {
        media["caption"].as_str().unwrap_or_default()
    } else {
        caption
    };
    let title = decode_entities(if caption.trim().is_empty() {
        username
    } else {
        caption
    });
    let slides: Vec<_> = if let Some(slides) = media["carousel_media"].as_array() {
        slides.iter().collect()
    } else if let Some(edges) = media["edge_sidecar_to_children"]["edges"].as_array() {
        edges.iter().filter_map(|edge| edge.get("node")).collect()
    } else {
        vec![media]
    };
    let mut had_video = false;
    let mut had_photo = false;
    let items = slides
        .into_iter()
        .filter_map(|slide| {
            if slide["media_type"].as_u64() == Some(2)
                || slide["is_video"].as_bool() == Some(true)
                || slide["__typename"].as_str() == Some("GraphVideo")
            {
                had_video = true;
                return None;
            }
            had_photo = true;
            let best = slide["image_versions2"]["candidates"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|candidate| {
                    let url = web_url(&decode_entities(candidate["url"].as_str()?)).ok()?;
                    let width = candidate["width"].as_u64().unwrap_or(0);
                    let height = candidate["height"].as_u64().unwrap_or(0);
                    Some((width.saturating_mul(height), url, candidate))
                })
                .max_by_key(|(area, _, _)| *area);
            if let Some((_, url, candidate)) = best {
                let mut item = image_item(url, &title);
                dimensions(&mut item, candidate, "width", "height");
                item.width = item.width.or_else(|| {
                    slide["original_width"]
                        .as_u64()
                        .and_then(|w| w.try_into().ok())
                });
                item.height = item.height.or_else(|| {
                    slide["original_height"]
                        .as_u64()
                        .and_then(|h| h.try_into().ok())
                });
                return Some(item);
            }
            let raw = text(slide, &["display_url", "display_src"]);
            let mut item = image_item(web_url(&decode_entities(raw)).ok()?, &title);
            dimensions(&mut item, &slide["dimensions"], "width", "height");
            Some(item)
        })
        .collect();
    if had_video && !had_photo {
        return Err("video post".into());
    }
    collection(title, username.into(), items)
}

pub fn parse_instagram_embed_html(
    page_url: &str,
    body: &str,
) -> std::result::Result<ImageCollection, String> {
    static MEDIA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""(shortcode_media|xdt_shortcode_media|edge_sidecar_to_children)"\s*:\s*"#)
            .unwrap()
    });
    static JSON_STRING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""(?:\\.|[^"\\])*""#).unwrap());
    let parse = |body: &str| {
        // Prefer the parent media object, which carries the author and caption.
        for key in [
            "shortcode_media",
            "xdt_shortcode_media",
            "edge_sidecar_to_children",
        ] {
            for found in MEDIA.captures_iter(body).filter(|found| &found[1] == key) {
                let tail = &body[found.get(0).unwrap().end()..];
                let mut values = serde_json::Deserializer::from_str(tail).into_iter::<Value>();
                if let Some(Ok(mut value)) = values.next() {
                    if key == "edge_sidecar_to_children" {
                        value = serde_json::json!({"edge_sidecar_to_children": value});
                    }
                    match instagram_collection(&value) {
                        result @ Ok(_) => return Some(result),
                        Err(err) if err == "video post" => return Some(Err(err)),
                        Err(_) => {}
                    }
                }
            }
        }
        None
    };
    let decoded = decode_entities(body);
    for source in [body, &decoded] {
        if let Some(result) = parse(source) {
            return result;
        }
        for quoted in JSON_STRING.find_iter(source).filter(|quoted| {
            let text = quoted.as_str();
            text.contains("shortcode_media") || text.contains("edge_sidecar_to_children")
        }) {
            if let Ok(json) = serde_json::from_str::<String>(quoted.as_str())
                && let Some(result) = parse(&json)
            {
                return result;
            }
        }
    }

    static IMG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)<img\b((?:[^"'<>]|"[^"]*"|'[^']*')*)>"#).unwrap());
    static ATTR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)([\w-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).unwrap()
    });
    let page_url = web_url(page_url)?;
    let properties = meta(body);
    let title = og_title(&properties, &page_url);
    let mut seen = std::collections::HashSet::new();
    let items = IMG
        .captures_iter(body)
        .filter_map(|tag| {
            let attrs: std::collections::HashMap<_, _> = ATTR
                .captures_iter(tag.get(1)?.as_str())
                .filter_map(|attr| {
                    Some((
                        attr[1].to_ascii_lowercase(),
                        (2..=4).find_map(|i| attr.get(i))?.as_str(),
                    ))
                })
                .collect();
            let class = attrs.get("class").copied().unwrap_or_default();
            let embedded = class
                .split_ascii_whitespace()
                .any(|class| class.starts_with("EmbeddedMediaImage"));
            let srcset = attrs.get("srcset").or_else(|| attrs.get("data-srcset"));
            if !embedded && srcset.is_none() {
                return None;
            }
            let best = srcset.and_then(|srcset| {
                srcset
                    .split(',')
                    .filter_map(|candidate| {
                        let mut fields = candidate.split_ascii_whitespace();
                        let url = resolve(&page_url, &decode_entities(fields.next()?)).ok()?;
                        let size = fields
                            .next()
                            .and_then(|n| n.trim_end_matches(['w', 'x']).parse::<f32>().ok())
                            .unwrap_or(1.);
                        Some((url, size))
                    })
                    .max_by(|a, b| a.1.total_cmp(&b.1))
            });
            let url = best.map(|(url, _)| url).or_else(|| {
                resolve(
                    &page_url,
                    &decode_entities(attrs.get("src").or_else(|| attrs.get("data-src"))?),
                )
                .ok()
            })?;
            seen.insert(url.clone()).then(|| {
                let mut item = image_item(url, &title);
                item.width = attrs.get("width").and_then(|width| width.parse().ok());
                item.height = attrs.get("height").and_then(|height| height.parse().ok());
                item
            })
        })
        .collect();
    collection(title, String::new(), items)
}

pub(super) fn text<'a>(value: &'a Value, fields: &[&str]) -> &'a str {
    fields
        .iter()
        .find_map(|key| value.get(key)?.as_str().filter(|s| !s.trim().is_empty()))
        .unwrap_or_default()
}

pub(super) fn dimensions(item: &mut ImageItem, value: &Value, width: &str, height: &str) {
    let read = |key: &str| {
        value
            .get(key)?
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0)
    };
    (item.width, item.height) = (read(width), read(height));
}

fn read_json(body: &str) -> std::result::Result<Value, String> {
    serde_json::from_str(body).map_err(|e| e.to_string())
}

fn collection(
    title: String,
    uploader: String,
    items: Vec<ImageItem>,
) -> std::result::Result<ImageCollection, String> {
    if items.is_empty() {
        return Err("no photos found".into());
    }
    Ok(ImageCollection {
        title: if title.trim().is_empty() {
            "image".into()
        } else {
            title
        },
        uploader,
        items,
    })
}

pub fn parse_reddit_json(body: &str) -> std::result::Result<ImageCollection, String> {
    let json = read_json(body)?;
    let data = json
        .pointer("/0/data/children/0/data")
        .or_else(|| json.pointer("/data/children/0/data"))
        .ok_or("Reddit response did not contain a post")?;
    let title = decode_entities(text(data, &["title"]));
    let uploader = text(data, &["author"]).to_owned();
    let mut items = Vec::new();
    if let Some(gallery) = data
        .pointer("/gallery_data/items")
        .and_then(Value::as_array)
    {
        for entry in gallery {
            let Some(id) = entry["media_id"].as_str() else {
                continue;
            };
            let media = &data["media_metadata"][id];
            let source = &media["s"];
            let raw = text(source, &["gif", "u"]);
            let Ok(url) = web_url(&decode_entities(raw)) else {
                continue;
            };
            let caption = text(entry, &["caption"]);
            let mut item = image_item(url, if caption.is_empty() { &title } else { caption });
            dimensions(&mut item, source, "x", "y");
            items.push(item);
        }
    } else if let Ok(url) = web_url(&decode_entities(text(
        data,
        &["url_overridden_by_dest", "url"],
    ))) && direct_image(&url)
    {
        items.push(image_item(url, &title));
    }
    collection(title, uploader, items)
}

pub fn parse_fxtwitter_json(body: &str) -> std::result::Result<ImageCollection, String> {
    let json = read_json(body)?;
    let tweet = &json["tweet"];
    let title = text(tweet, &["text"]).to_owned();
    let uploader = text(&tweet["author"], &["name", "screen_name"]).to_owned();
    let items = tweet
        .pointer("/media/photos")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|photo| {
            let url = web_url(photo["url"].as_str()?).ok()?;
            let label = text(photo, &["altText", "alt_text"]);
            let mut item = image_item(url, if label.is_empty() { &title } else { label });
            dimensions(&mut item, photo, "width", "height");
            Some(item)
        })
        .collect();
    collection(title, uploader, items)
}

pub fn parse_bluesky_json(body: &str) -> std::result::Result<ImageCollection, String> {
    let json = read_json(body)?;
    let post = &json["thread"]["post"];
    let title = text(&post["record"], &["text"]).to_owned();
    let uploader = text(&post["author"], &["displayName", "handle"]).to_owned();
    let embed = &post["embed"];
    let images = embed["images"]
        .as_array()
        .or_else(|| embed.pointer("/media/images").and_then(Value::as_array));
    let items = images
        .into_iter()
        .flatten()
        .filter_map(|photo| {
            let url = web_url(photo["fullsize"].as_str()?).ok()?;
            let alt = text(photo, &["alt"]);
            let mut item = image_item(url, if alt.is_empty() { &title } else { alt });
            dimensions(&mut item, &photo["aspectRatio"], "width", "height");
            Some(item)
        })
        .collect();
    collection(title, uploader, items)
}

pub fn parse_pinterest_html(
    base_url: &str,
    body: &str,
) -> std::result::Result<ImageCollection, String> {
    static ORIGINAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)https?://i\.pinimg\.com/originals/[^\s"'<>\\]+"#).unwrap()
    });
    let base = web_url(base_url)?;
    let decoded = decode_entities(body)
        .replace(r"\/", "/")
        .replace(r"\u002F", "/")
        .replace(r"\u002f", "/");
    if let Some(url) = ORIGINAL
        .find(&decoded)
        .and_then(|m| web_url(m.as_str()).ok())
    {
        let properties = meta(body);
        let title = og_title(&properties, &url);
        return Ok(single(url, title, String::new()));
    }
    let item = parse_og_image_html(base.as_str(), body)?;
    if item
        .items
        .iter()
        .all(|item| web_url(&item.url).is_ok_and(|url| url.host_str() == Some("i.pinimg.com")))
    {
        return Ok(item);
    }
    Err("Pinterest page did not contain a pin image".into())
}

pub fn parse_og_image_html(
    base_url: &str,
    body: &str,
) -> std::result::Result<ImageCollection, String> {
    let base = web_url(base_url)?;
    let properties = meta(body);
    let url = [
        "og:image:secure_url",
        "og:image",
        "og:image:url",
        "twitter:image",
        "twitter:image:src",
    ]
    .into_iter()
    .find_map(|key| {
        properties
            .iter()
            .filter(|(name, _)| name == key)
            .find_map(|(_, value)| resolve(&base, value.trim()).ok())
    })
    .ok_or("page did not contain an HTTP or HTTPS image URL")?;
    let title = og_title(&properties, &url);
    let mut collection = single(url, title, String::new());
    let size = |key: &str| {
        properties
            .iter()
            .find(|(name, _)| name == key)
            .and_then(|(_, value)| value.parse().ok())
            .filter(|&n| n > 0)
    };
    let item = &mut collection.items[0];
    (item.width, item.height) = (size("og:image:width"), size("og:image:height"));
    Ok(collection)
}

fn og_title(properties: &[(String, String)], url: &Url) -> String {
    for key in ["og:title", "twitter:title"] {
        if let Some((_, title)) = properties
            .iter()
            .find(|(name, value)| name == key && !value.trim().is_empty())
        {
            return title.clone();
        }
    }
    path_title(url)
}

fn meta(body: &str) -> Vec<(String, String)> {
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)<meta\b((?:[^"'<>]|"[^"]*"|'[^']*')*)>"#).unwrap());
    static ATTR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)([^\s=/>]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).unwrap()
    });
    TAG.captures_iter(body)
        .filter_map(|tag| {
            let mut name = None;
            let mut content = None;
            for captures in ATTR.captures_iter(tag.get(1)?.as_str()) {
                let value = (2..=4).find_map(|i| captures.get(i))?.as_str();
                match captures[1].to_ascii_lowercase().as_str() {
                    "property" | "name" => name = Some(value.to_ascii_lowercase()),
                    "content" => content = Some(decode_entities(value)),
                    _ => {}
                }
            }
            Some((name?, content.filter(|value| !value.trim().is_empty())?))
        })
        .collect()
}

pub(super) fn decode_entities(value: &str) -> String {
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"&(#(?:[xX][0-9a-fA-F]+|[0-9]+)|amp|quot|apos|lt|gt|nbsp);").unwrap()
    });
    ENTITY
        .replace_all(value, |captures: &regex::Captures<'_>| {
            let entity = &captures[1];
            match entity {
                "amp" => "&".into(),
                "quot" => "\"".into(),
                "apos" => "'".into(),
                "lt" => "<".into(),
                "gt" => ">".into(),
                "nbsp" => "\u{a0}".into(),
                _ => {
                    let number = &entity[1..];
                    number
                        .strip_prefix(['x', 'X'])
                        .map_or_else(
                            || number.parse().ok(),
                            |hex| u32::from_str_radix(hex, 16).ok(),
                        )
                        .and_then(char::from_u32)
                        .map_or_else(|| captures[0].to_owned(), |c| c.to_string())
                }
            }
        })
        .into_owned()
}

pub fn convert_image_bytes(
    bytes: &[u8],
    target_format: &str,
) -> std::result::Result<(Vec<u8>, &'static str), String> {
    let source = ::image::guess_format(bytes).map_err(|e| e.to_string())?;
    let (format, ext) = match target_format {
        "original" => {
            let extension = if source == ImageFormat::Jpeg {
                "jpg"
            } else {
                *source
                    .extensions_str()
                    .first()
                    .ok_or("unknown image extension")?
            };
            return Ok((bytes.to_vec(), extension));
        }
        "png" => (ImageFormat::Png, "png"),
        "jpg" => (ImageFormat::Jpeg, "jpg"),
        "webp" => (ImageFormat::WebP, "webp"),
        _ => return Err("unknown image format".into()),
    };
    let mut image =
        ::image::load_from_memory_with_format(bytes, source).map_err(|e| e.to_string())?;
    if format == ImageFormat::Jpeg {
        image = image.into_rgb8().into();
    }
    let mut output = Cursor::new(Vec::new());
    image
        .write_to(&mut output, format)
        .map_err(|e| e.to_string())?;
    Ok((output.into_inner(), ext))
}

/// `collection` is what a lookup already found on the page; without it the page is read again.
pub fn download(
    req: EngineRequest,
    collection: Option<ImageCollection>,
    target_format: &'static str,
) -> thread::JoinHandle<()> {
    let EngineRequest { url, title_hint, dir, temp, ip_version, dedup, overwrite_mode, auth, shared, cancel, .. } = req;
    start_job(shared, cancel, temp, move |shared, cancel, temp| {
        let client = http_client_no_redirect(30, ip_version)?;
        let origin_was_https = web_url(&url)?.scheme() == "https";
        let collection = match collection {
            Some(collection) => collection,
            None => extract_using(&client, &url, &auth)?,
        };
        let title = title_hint
            .filter(|title| !title.trim().is_empty())
            .unwrap_or(collection.title);
        {
            let mut progress = shared.lock().unwrap();
            (progress.title, progress.uploader) = (title.clone(), collection.uploader);
        }
        let transfer = Transfer::new(shared, cancel, None);
        let output = temp.join("output");
        fs::create_dir_all(&output)?;
        let count = collection.items.len();
        let mut files = Vec::new();
        let mut size = 0;
        for (index, item) in collection.items.into_iter().enumerate() {
            cancel.check()?;
            let item_url = web_url(&item.url)?;
            let item_auth = if origin_was_https && item_url.scheme() == "http" {
                &RequestAuth::default()
            } else {
                &auth
            };
            let response = get_with_auth(&client, &item_url, item_auth)?;
            let mut bytes = Vec::new();
            transfer.copy(response, &mut bytes, Some(MEDIA_MAX))?;
            let (bytes, ext) = convert_image_bytes(&bytes, target_format)?;
            let name = if count > 1 {
                with_suffix(&title, &format!(" - {:03}.{ext}", index + 1))
            } else {
                with_extension(&title, ext)
            };
            let path = output.join(name);
            fs::write(&path, &bytes)?;
            files.push(path);
            size += bytes.len() as u64;
        }
        cancel.check()?;
        let mut first = None;
        for file in files {
            let delivered = publish(&file, &dir, overwrite_mode, dedup)?;
            first.get_or_insert(delivered);
        }
        Ok((first.ok_or("no photos found")?, size))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::Shared;

    #[test]
    fn recognizes_only_specialized_image_routes() {
        for url in [
            "https://cdn.test/picture.JPEG?token=123",
            "https://i.redd.it/image",
            "https://pbs.twimg.com/media/photo?format=png",
            "https://i.pinimg.com/originals/photo",
            "https://pin.it/123",
            "https://www.pinterest.com/pin/123/",
            "https://www.reddit.com/gallery/abc",
            "https://old.reddit.com/r/pics/comments/abc/title/",
            "https://x.com/artist/status/123",
            "https://mobile.twitter.com/artist/status/123/photo/1",
            "https://bsky.app/profile/artist.test/post/abc",
            "https://instagram.com/p/abc/",
        ] {
            assert!(is_natively_covered(url), "{url}");
        }
        for url in [
            "https://www.pixiv.net/en/artworks/123",
            "https://imgur.com/a/abc",
            "https://danbooru.donmai.us/posts/123",
            "https://pinterest.com/artist",
            "https://reddit.com/r/pics",
            "https://twitter.com/artist/status/abc",
            "https://bsky.app/profile/artist.test",
            "https://bsky.app/profile/artist.test/post/",
            "https://instagram.com/artist",
            "https://x.com.example.test/artist/status/123",
            "file:///tmp/photo.jpg",
        ] {
            assert!(!is_natively_covered(url), "{url}");
        }
    }

    #[test]
    fn reads_instagram_shortcodes_with_urlsafe_base64_and_checks_overflow() {
        assert_eq!(shortcode_to_media_id("BA"), Some(64));
        assert_eq!(shortcode_to_media_id("-_"), Some(62 * 64 + 63));
        assert_eq!(
            shortcode_to_media_id("ChvxTMqB16G"),
            Some(2913764307471130246)
        );
        assert_eq!(shortcode_to_media_id(&"_".repeat(22)), None);
        assert_eq!(shortcode_to_media_id(""), None);
        assert_eq!(shortcode_to_media_id("BA%2F"), None);
        for route in ["p", "reel", "tv"] {
            assert!(is_instagram_post(&format!(
                "https://www.instagram.com/{route}/BA/?utm_source=test"
            )));
        }
        assert!(!is_instagram_post(
            "https://instagram.com.example.test/p/BA/"
        ));
        assert!(!is_instagram_post("https://instagram.com/p/BA/extra"));
    }

    #[test]
    fn reads_best_instagram_api_photo_and_all_photo_slides() {
        let photo = |url: &str| {
            serde_json::json!({
                "media_type": 1,
                "image_versions2": {"candidates": [
                    {"url": "https://cdn.test/small.jpg", "width": 100, "height": 200},
                    {"url": url, "width": 800, "height": 700},
                    {"url": "file:///ignored", "width": 2000, "height": 2000},
                ]}
            })
        };
        let mut single = photo("https://cdn.test/one.jpg");
        single["user"] = serde_json::json!({"username": "alice"});
        single["caption"] = serde_json::json!({"text": "A & B"});
        let response = serde_json::json!({"items": [single]}).to_string();
        let result = parse_instagram_api_json(&response).unwrap();
        assert_eq!(
            (result.title.as_str(), result.uploader.as_str()),
            ("A & B", "alice")
        );
        assert_eq!(result.items[0].url, "https://cdn.test/one.jpg");
        assert_eq!(
            (result.items[0].width, result.items[0].height),
            (Some(800), Some(700))
        );
        let video =
            serde_json::json!({"media_type": 2, "display_url": "https://cdn.test/video-cover.jpg"});
        let slides = serde_json::json!({"items": [{"media_type": 8, "carousel_media": [
            photo("https://cdn.test/one.jpg"), photo("https://cdn.test/two.jpg"), photo("https://cdn.test/three.jpg")
        ]}]});
        let result = parse_instagram_api_json(&slides.to_string()).unwrap();
        assert_eq!(
            result
                .items
                .iter()
                .map(|item| item.url.as_str())
                .collect::<Vec<_>>(),
            [
                "https://cdn.test/one.jpg",
                "https://cdn.test/two.jpg",
                "https://cdn.test/three.jpg"
            ]
        );
        let mixed = serde_json::json!({"items": [{"media_type": 8, "carousel_media": [
            photo("https://cdn.test/one.jpg"), video, photo("https://cdn.test/three.jpg")
        ]}]});
        assert_eq!(
            parse_instagram_api_json(&mixed.to_string())
                .unwrap()
                .items
                .len(),
            2
        );
        assert_eq!(
            parse_instagram_api_json(&serde_json::json!({"items": [video]}).to_string()),
            Err("video post".into())
        );
    }

    const INSTAGRAM_GRAPHQL: &str = r#"{"data":{"shortcode_media":{"__typename":"GraphSidecar",
        "owner":{"username":"alice"},"edge_media_to_caption":{"edges":[{"node":{"text":"Three slides"}}]},
        "edge_sidecar_to_children":{"edges":[
        {"node":{"display_url":"https://cdn.test/1.jpg","dimensions":{"width":1600,"height":900}}},
        {"node":{"display_url":"https://cdn.test/video.jpg","is_video":true}},
        {"node":{"display_url":"https://cdn.test/3.jpg"}}
    ]}}}}"#;

    #[test]
    fn reads_instagram_graphql_carousel_and_skips_video_slides() {
        let result = parse_instagram_graphql_json(INSTAGRAM_GRAPHQL).unwrap();
        assert_eq!(
            (result.title.as_str(), result.uploader.as_str()),
            ("Three slides", "alice")
        );
        assert_eq!(result.items[0].width, Some(1600));
        assert_eq!(result.items[1].url, "https://cdn.test/3.jpg");
        assert_eq!(result.items.len(), 2);
        assert_eq!(
            parse_instagram_graphql_json(
                r#"{"data":{"shortcode_media":{"__typename":"GraphVideo"}}}"#
            ),
            Err("video post".into())
        );
    }

    #[test]
    fn reads_instagram_embed_json_and_srcset_fallback() {
        let url = "https://www.instagram.com/p/BA/embed/captioned/";
        let encoded = serde_json::to_string(INSTAGRAM_GRAPHQL).unwrap();
        let carousel = format!("<script>load({encoded});</script>");
        let result = parse_instagram_embed_html(url, &carousel).unwrap();
        assert_eq!(result.items.len(), 2);
        assert_eq!(result.title, "Three slides");
        let single = r#"<meta property="og:title" content="Photo &amp; caption">
            <img class="EmbeddedMediaImage" src="https://cdn.test/small.jpg"
                 srcset="https://cdn.test/small.jpg 320w, https://cdn.test/large.jpg 1080w"
                 width="1080" height="800">"#;
        let result = parse_instagram_embed_html(url, single).unwrap();
        assert_eq!(result.title, "Photo & caption");
        assert_eq!(result.items[0].url, "https://cdn.test/large.jpg");
        assert_eq!(result.items[0].width, Some(1080));
        let multi = format!(r#"{single}<img srcset="https://cdn.test/another.jpg 640w">"#);
        assert_eq!(
            parse_instagram_embed_html(url, &multi).unwrap().items.len(),
            2
        );
    }

    #[test]
    fn downloads_image_items_with_scoped_credentials() {
        use super::super::tests::{TestDir, TestServer, reply, test_auth};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = TestDir::new();
        let mut png = Cursor::new(Vec::new());
        ::image::DynamicImage::new_rgb8(1, 1)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let page_reads = AtomicUsize::new(0);
        let server = TestServer::new(move |socket, request| {
            assert!(request.contains("authorization: Bearer loopback-test"));
            assert!(request.contains("cookie: sid=loopback"));
            if request.starts_with("GET /page ") {
                assert_eq!(page_reads.fetch_add(1, Ordering::Relaxed), 0);
                reply(
                    socket,
                    "200 OK",
                    "Content-Type: text/html\r\n",
                    br#"<meta property="og:title" content="page"><meta property="og:image" content="/photo.png">"#,
                );
            } else {
                assert!(request.starts_with("GET /photo.png "));
                reply(socket, "200 OK", "Content-Type: image/png\r\n", &png);
            }
        });
        let url = server.url("/page");
        let auth = test_auth("127.0.0.1");
        let collection = extract_with_auth(&url, "ipv4", &auth).unwrap();
        assert_eq!(collection.items[0].url, server.url("/photo.png"));
        let dest = dir.0.join("dest");
        let shared = Shared::default();
        let req = EngineRequest {
            url,
            dir: dest.clone(),
            temp: dir.0.join("job"),
            ip_version: "ipv4",
            overwrite_mode: "replace",
            auth,
            shared: shared.clone(),
            ..Default::default()
        };
        download(req, Some(collection), "original").join().unwrap();
        assert!(matches!(
            shared.lock().unwrap().state,
            crate::download::State::Done(_)
        ));
        assert!(dest.join("page.png").is_file());
    }

    #[test]
    fn reads_reddit_gallery_in_display_order() {
        let body = r#"[{"data":{"children":[{"data":{"title":"A &amp; B","author":"cat",
          "gallery_data":{"items":[{"media_id":"b"},{"media_id":"a"}]},
          "media_metadata":{"a":{"s":{"u":"https://i.redd.it/a.png?x=1&amp;y=2","x":20,"y":30}},
                            "b":{"s":{"gif":"https://i.redd.it/b.gif","x":30,"y":40}}}}}]}}]"#;
        let result = parse_reddit_json(body).unwrap();
        assert_eq!(result.title, "A & B");
        assert_eq!(result.uploader, "cat");
        assert_eq!(result.items[0].ext, "gif");
        assert_eq!(result.items[0].width, Some(30));
        assert_eq!(result.items[1].url, "https://i.redd.it/a.png?x=1&y=2");
        let single = r#"{"data":{"children":[{"data":{"url_overridden_by_dest":"https://i.redd.it/s.jpg"}}]}}"#;
        assert_eq!(parse_reddit_json(single).unwrap().items.len(), 1);
    }

    #[test]
    fn reads_only_fxtwitter_photos() {
        let body = r#"{"tweet":{"text":"hello","author":{"name":"Ada"},"media":{"photos":[
          {"url":"https://pbs.twimg.com/media/abc?format=png","width":320,"height":240},
          {"url":"file:///tmp/no.jpg"}]}}}"#;
        let result = parse_fxtwitter_json(body).unwrap();
        assert_eq!(result.uploader, "Ada");
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].ext, "png");
        assert_eq!(result.items[0].height, Some(240));
        assert!(
            parse_fxtwitter_json(
                r#"{"tweet":{"media":{"videos":[{"url":"https://example.com/v.mp4"}]}}}"#
            )
            .is_err()
        );
    }

    #[test]
    fn reads_fullsize_bluesky_images() {
        let body = r#"{"thread":{"post":{"record":{"text":"image post"},"author":{"handle":"u.example"},
          "embed":{"media":{"images":[{"thumb":"https://example.com/small.jpg",
          "fullsize":"https://example.com/large.jpg","alt":"caption","aspectRatio":{"width":4,"height":3}}]}}}}}"#;
        let result = parse_bluesky_json(body).unwrap();
        assert_eq!(result.uploader, "u.example");
        assert_eq!(result.items[0].url, "https://example.com/large.jpg");
        assert_eq!(result.items[0].title, "caption");
        assert_eq!(result.items[0].width, Some(4));
    }

    #[test]
    fn prefers_pinterest_originals_and_reads_html_metadata() {
        let pin = r#"<meta property="og:image" content="https://i.pinimg.com/736x/x.jpg">
          <script>{"image":"https:\/\/i.pinimg.com\/originals\/aa\/bb\/x.jpg"}</script>"#;
        assert_eq!(
            parse_pinterest_html("https://pin.it/123", pin)
                .unwrap()
                .items[0]
                .url,
            "https://i.pinimg.com/originals/aa/bb/x.jpg"
        );

        let html = r#"<META content="A &quot;title&quot;" PROPERTY='og:title'>
          <meta property="og:image:secure_url" content="javascript:alert(1)">
          <meta content='/img/a.png?x=1&amp;y=2' property='og:image'>
          <meta property="og:image:width" content=123>
          <meta name=twitter:image content=https://example.com/b.png>"#;
        let result = parse_og_image_html("https://example.com/post", html).unwrap();
        assert_eq!(result.title, "A \"title\"");
        assert_eq!(result.items[0].url, "https://example.com/img/a.png?x=1&y=2");
        assert_eq!(result.items[0].width, Some(123));
        assert!(
            parse_og_image_html(
                "https://example.com",
                "<meta property='og:image' content='file:///a.jpg'>"
            )
            .is_err()
        );
    }

    #[test]
    fn downloads_and_converts_an_image_from_a_web_page() {
        use super::super::tests::{TestDir, TestServer, reply};
        use crate::download::State;

        let mut png = Cursor::new(Vec::new());
        ::image::DynamicImage::new_rgba8(4, 3)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let server = TestServer::new(move |socket, request| {
            if request.starts_with("GET /page ") {
                reply(
                    socket,
                    "200 OK",
                    "Content-Type: text/html\r\n",
                    b"<meta property='og:image' content='/asset'>",
                );
            } else if request.starts_with("GET /asset ") {
                reply(socket, "200 OK", "Content-Type: image/png\r\n", &png);
            } else {
                reply(socket, "404 Not Found", "", b"");
            }
        });
        let collection = extract(&server.url("/asset"), "ipv4").unwrap();
        assert_eq!(collection.items[0].ext, "png");
        let dir = TestDir::new();
        let dest = dir.0.join("downloads");
        let temp = dir.0.join("job");
        let shared = Shared::default();
        let req = EngineRequest {
            url: server.url("/page"),
            title_hint: Some("a photo".into()),
            dir: dest.clone(),
            temp: temp.clone(),
            ip_version: "ipv4",
            overwrite_mode: "replace",
            shared: shared.clone(),
            ..Default::default()
        };
        download(req, None, "webp").join().unwrap();
        let progress = shared.lock().unwrap();
        let State::Done(path) = &progress.state else {
            if let State::Failed(error) = &progress.state {
                panic!("{error}");
            }
            panic!("image job did not finish");
        };
        assert_eq!(path, &dest.join("a photo.webp"));
        let image = ::image::open(path).unwrap();
        assert_eq!((image.width(), image.height()), (4, 3));
        assert!(!temp.exists());
    }

    #[test]
    fn converts_images_without_modifying_originals() {
        crate::check::cases(25, |r| {
            let (w, h) = (r.below(8) as u32 + 1, r.below(8) as u32 + 1);
            let input = ::image::DynamicImage::ImageRgba8(::image::RgbaImage::from_pixel(
                w,
                h,
                ::image::Rgba([20, 50, 100, 125]),
            ));
            let mut png = Cursor::new(Vec::new());
            input.write_to(&mut png, ImageFormat::Png).unwrap();
            let png = png.into_inner();
            assert_eq!(
                convert_image_bytes(&png, "original").unwrap(),
                (png.clone(), "png")
            );
            for (ext, format) in [
                ("png", ImageFormat::Png),
                ("jpg", ImageFormat::Jpeg),
                ("webp", ImageFormat::WebP),
            ] {
                let (bytes, actual) = convert_image_bytes(&png, ext).unwrap();
                assert_eq!(actual, ext);
                assert_eq!(::image::guess_format(&bytes).unwrap(), format);
                let output = ::image::load_from_memory(&bytes).unwrap();
                assert_eq!((output.width(), output.height()), (w, h));
            }
        });
        assert!(convert_image_bytes(b"<html>", "original").is_err());
    }

    /// B-20: every photo slide of a carousel is kept and no video slide becomes a picture.
    #[test]
    fn carousels_keep_exactly_their_photo_slides() {
        crate::check::cases(1000, |r| {
            let slides: Vec<Value> = (0..1 + r.below(10))
                .map(|i| {
                    let photo = r.coin();
                    let mut slide = serde_json::json!({"media_type": if photo { 1 } else { 2 }});
                    if photo || r.coin() {
                        slide["image_versions2"] = serde_json::json!({"candidates": [{"url": format!("https://cdn.test/{i}.jpg"), "width": 10, "height": 10}]});
                    }
                    if !photo {
                        slide["video_versions"] = serde_json::json!([{"url": format!("https://cdn.test/{i}.mp4")}]);
                    }
                    slide
                })
                .collect();
            let photos = slides.iter().filter(|s| s["media_type"] == 1).count();
            let body = serde_json::json!({"items": [{"media_type": 8, "carousel_media": slides}]}).to_string();
            match parse_instagram_api_json(&body) {
                Ok(found) => {
                    assert_eq!(found.items.len(), photos);
                    assert!(found.items.iter().all(|item| item.url.ends_with(".jpg")));
                }
                Err(_) => assert_eq!(photos, 0),
            }
        });
    }

    /// B-21: shortcodes decode without overflow, and back again.
    #[test]
    fn shortcodes_round_trip_or_are_refused() {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let encode = |mut id: u128| {
            let mut out = Vec::new();
            while id > 0 {
                out.push(ALPHABET[(id % 64) as usize]);
                id /= 64;
            }
            out.reverse();
            String::from_utf8(out).unwrap()
        };
        crate::check::cases(5000, |r| {
            let mut code: String = (0..r.below(31)).map(|_| *r.pick(ALPHABET) as char).collect();
            if r.below(4) == 0 {
                code.push_str(&r.string(5));
            }
            match shortcode_to_media_id(&code) {
                Some(id) => assert_eq!(encode(id), code.trim_start_matches('A'), "{code}"),
                None => assert!(
                    code.is_empty() || code.bytes().any(|b| !ALPHABET.contains(&b)) || code.trim_start_matches('A').len() >= 22,
                    "{code}"
                ),
            }
        });
    }
}
