//! Image metadata from the optional gallery extractor.

use std::{
    collections::{HashMap, HashSet},
    io::{self, Read},
    process::{Command, ExitStatus, Stdio},
    sync::{LazyLock, mpsc},
    thread,
    time::{Duration, Instant},
};

use reqwest::header::HeaderValue;
use serde_json::Value;

use super::{RequestAuth, image, web_url};

const NO_PHOTOS: &str = "no photos found";
const TIMED_OUT: &str = "image lookup timed out";
const FAILED: &str = "couldn't read the image gallery";

pub fn args(url: &str, cookies_from: &str, limit: usize) -> Vec<String> {
    let range = format!("1-{}", limit.clamp(1, 300));
    let mut args = [
        "--dump-json",
        "--range",
        &range,
        "-o",
        "output.private=true",
    ]
    .map(String::from)
    .to_vec();
    if cookies_from != "none" {
        args.extend(["--cookies-from-browser".into(), cookies_from.into()]);
    }
    args.extend(["--".into(), url.into()]);
    args
}

pub fn parse_dump_json(
    body: &str,
) -> std::result::Result<(image::ImageCollection, HashMap<String, String>), String> {
    let values = serde_json::Deserializer::from_str(body)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| FAILED.to_string())?;
    // The default is one array of messages. JSONL emits the same message tuples individually.
    let messages = match values.as_slice() {
        [Value::Array(rows)] if rows.first().is_none_or(Value::is_array) => rows,
        _ => &values,
    };
    let mut title = "";
    let mut item_title = "";
    let mut uploader = "";
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    let mut headers = HashMap::new();

    for message in messages {
        let Some(parts) = message.as_array() else {
            continue;
        };
        match parts.as_slice() {
            [kind, meta] if kind.as_i64() == Some(-1) => {
                return Err(clean_error(image::text(meta, &["message", "error"])));
            }
            [kind, meta] if kind.as_i64() == Some(2) => {
                if title.is_empty() {
                    title = image::text(
                        meta,
                        &["title", "album", "gallery", "subcategory", "category"],
                    );
                }
                if uploader.is_empty() {
                    uploader = uploader_name(meta);
                }
            }
            [kind, Value::String(raw_url), meta] if kind.as_i64() == Some(3) => {
                let Ok(url) = web_url(raw_url) else { continue };
                let filename = image::text(meta, &["filename", "title"]);
                let ext = image::text(meta, &["extension"])
                    .trim()
                    .trim_start_matches('.');
                let path_ext = crate::download::extension(url.path());
                let ext = if ext.is_empty() {
                    path_ext
                } else {
                    ext.to_ascii_lowercase()
                };
                if matches!(
                    ext.as_str(),
                    "mp4" | "m4v" | "mov" | "webm" | "mkv" | "mp3" | "m4a" | "zip"
                ) || !seen.insert(url.clone())
                {
                    continue;
                }
                let name = if filename.is_empty() {
                    image::path_title(&url)
                } else {
                    filename.into()
                };
                let mut item = image::image_item(url, &name);
                if !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    item.ext = match ext.as_str() {
                        "jpeg" => "jpg".into(),
                        "tif" => "tiff".into(),
                        _ => ext,
                    };
                }
                image::dimensions(&mut item, meta, "width", "height");
                if item_title.is_empty() {
                    item_title = image::text(meta, &["title"]);
                }
                if uploader.is_empty() {
                    uploader = uploader_name(meta);
                }
                collect_headers(&mut headers, &meta["_http_headers"]);
                items.push(item);
            }
            _ => {}
        }
    }

    let first = items.first().ok_or(NO_PHOTOS)?;
    let title = [title, item_title, &first.title]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("image");
    Ok((
        image::ImageCollection {
            title: title.into(),
            uploader: uploader.into(),
            items,
        },
        headers,
    ))
}

fn uploader_name(meta: &Value) -> &str {
    [
        image::text(&meta["author"], &["name"]),
        image::text(&meta["user"], &["name"]),
        image::text(meta, &["uploader", "username", "artist"]),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_default()
}

fn collect_headers(headers: &mut HashMap<String, String>, meta: &Value) {
    let Some(entries) = meta.as_object() else {
        return;
    };
    for (name, value) in entries {
        let name = match name.to_ascii_lowercase().as_str() {
            "referer" => "Referer",
            "user-agent" => "User-Agent",
            "origin" => "Origin",
            _ => continue,
        };
        if let Some(value) = value.as_str().map(str::trim).filter(|v| !v.is_empty())
            && HeaderValue::from_str(value).is_ok()
        {
            headers.entry(name.into()).or_insert_with(|| value.into());
        }
    }
}

fn clean_error(raw: &str) -> String {
    static PROGRAM: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new("(?i)gallery-dl").unwrap());
    let line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(NO_PHOTOS);
    PROGRAM.replace_all(line, "the downloader").into_owned()
}

pub fn extract(
    url: &str,
    cookies_from: &str,
    limit: usize,
) -> std::result::Result<(image::ImageCollection, RequestAuth), String> {
    web_url(url)?;
    let mut cmd = crate::tools::gallery_dl().ok_or(NO_PHOTOS)?;
    cmd.args(args(url, cookies_from, limit))
        .env("PYTHONIOENCODING", "utf-8");
    let (status, stdout, stderr) = output(&mut cmd, Duration::from_secs(30))?;
    if !status.success() && stdout.is_empty() {
        return Err(clean_error(&String::from_utf8_lossy(&stderr)));
    }
    let (mut collection, headers) = parse_dump_json(&String::from_utf8_lossy(&stdout))?;
    if !status.success() {
        return Err(clean_error(&String::from_utf8_lossy(&stderr)));
    }
    collection.items.truncate(limit.clamp(1, 300));
    let auth = image_auth(&collection, headers);
    Ok((collection, auth))
}

fn image_auth(
    collection: &image::ImageCollection,
    mut headers: HashMap<String, String>,
) -> RequestAuth {
    let mut hosts: Vec<_> = collection
        .items
        .iter()
        .filter_map(|item| web_url(&item.url).ok()?.host_str().map(str::to_owned))
        .collect();
    hosts.sort_unstable();
    hosts.dedup();
    // Pixiv's regular artwork extractor can set the referer on its session instead of the items.
    if hosts == ["i.pximg.net"] {
        headers
            .entry("Referer".into())
            .or_insert_with(|| "https://www.pixiv.net/".into());
    }
    RequestAuth::for_domains(hosts, headers, Vec::new()).only_listed_hosts()
}

fn output(cmd: &mut Command, timeout: Duration) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| FAILED.to_string())?;
    let deadline = Instant::now() + timeout;
    let stdout = drain(child.stdout.take().unwrap(), 16 * 1024 * 1024);
    let stderr = drain(child.stderr.take().unwrap(), 128 * 1024);

    let status = loop {
        let error = match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(25));
                continue;
            }
            Ok(None) => TIMED_OUT,
            Err(_) => FAILED,
        };
        let _ = child.kill();
        let _ = child.wait();
        return Err(error.into());
    };
    let receive = |pipe: mpsc::Receiver<io::Result<Vec<u8>>>| {
        pipe.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => TIMED_OUT.to_string(),
                mpsc::RecvTimeoutError::Disconnected => FAILED.to_string(),
            })?
            .map_err(|_| FAILED.to_string())
    };
    Ok((status, receive(stdout)?, receive(stderr)?))
}

fn drain(pipe: impl Read + Send + 'static, limit: u64) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = pipe.take(limit + 1).read_to_end(&mut bytes).and_then(|n| {
            if n as u64 > limit {
                Err(io::Error::other("extractor output too large"))
            } else {
                Ok(bytes)
            }
        });
        let _ = tx.send(result);
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_is_always_the_last_positional_argument() {
        crate::check::cases(3000, |rng| {
            let url = if rng.coin() {
                rng.string(100)
            } else {
                format!("--exec={}", rng.string(100))
            };
            let browser = if rng.coin() {
                "none".to_owned()
            } else {
                rng.string(100)
            };
            let limit = if rng.coin() {
                rng.below(303)
            } else {
                rng.next() as usize
            };
            let built = args(&url, &browser, limit);
            assert_eq!(&built[..2], ["--dump-json", "--range"]);
            assert_eq!(built[2], format!("1-{}", limit.clamp(1, 300)));
            assert_eq!(&built[3..5], ["-o", "output.private=true"]);
            let tail = &built[5..];
            if browser == "none" {
                assert_eq!(tail, ["--", url.as_str()]);
            } else {
                assert_eq!(
                    tail,
                    [
                        "--cookies-from-browser",
                        browser.as_str(),
                        "--",
                        url.as_str()
                    ]
                );
            }
        });
    }

    #[test]
    fn reads_pixiv_gallery_and_only_valid_image_headers() {
        let body = r#"[
            [2, {"title": "空の旅", "user": {"name": "Artist"}}],
            [3, "https://i.pximg.net/first.png", {
                "filename": "first page", "width": 800, "height": 600,
                "_http_headers": {
                    "rEfErEr": "https://www.pixiv.net/", "Cookie": "sid=private",
                    "Connection": "keep-alive", "Authorization": "Bearer private",
                    "Origin": "https://www.pixiv.net", "User-Agent": "test agent"
                }
            }],
            [3, "https://i.pximg.net/second", {"title":"second page", "extension":".JPEG", "width":0}],
            [3, "https://i.pximg.net/first.png", {"filename": "duplicate"}]
        ]"#;
        let (found, headers) = parse_dump_json(body).unwrap();
        assert_eq!(found.title, "空の旅");
        assert_eq!(found.uploader, "Artist");
        assert_eq!(
            found
                .items
                .iter()
                .map(|i| i.url.as_str())
                .collect::<Vec<_>>(),
            [
                "https://i.pximg.net/first.png",
                "https://i.pximg.net/second"
            ]
        );
        let first = &found.items[0];
        assert_eq!(
            (
                first.title.as_str(),
                first.ext.as_str(),
                first.width,
                first.height
            ),
            ("first page", "png", Some(800), Some(600))
        );
        let second = &found.items[1];
        assert_eq!(
            (second.title.as_str(), second.ext.as_str(), second.width),
            ("second page", "jpg", None)
        );
        assert_eq!(
            headers,
            HashMap::from([
                ("Referer".into(), "https://www.pixiv.net/".into()),
                ("Origin".into(), "https://www.pixiv.net".into()),
                ("User-Agent".into(), "test agent".into()),
            ])
        );
    }

    #[test]
    fn reads_a_single_danbooru_image_from_json_lines() {
        let body = r#"
          [2, {"album": "Illustrations", "author": {"name": "Example"}}]
          [3, "https://cdn.donmai.us/a.webp", {"title":"First", "width":4294967296, "height":42, "_http_headers":{"Referer":"bad\r\nCookie: injected"}}]
        "#;
        let (found, headers) = parse_dump_json(body).unwrap();
        assert_eq!(
            (found.title.as_str(), found.uploader.as_str()),
            ("Illustrations", "Example")
        );
        assert_eq!(found.items.len(), 1);
        assert_eq!(
            (found.items[0].width, found.items[0].height),
            (None, Some(42))
        );
        assert!(headers.is_empty());

        let single = r#"[3, "https://cdn.donmai.us/My%20picture.png", {"artist":"Other"}]"#;
        let (found, _) = parse_dump_json(single).unwrap();
        assert_eq!(
            (found.title.as_str(), found.uploader.as_str()),
            ("My picture", "Other")
        );
    }

    #[test]
    fn reports_clean_errors_and_refuses_non_web_urls() {
        assert_eq!(
            parse_dump_json(r#"[[-1, {"error":"AuthenticationError", "message":"Login required.\nRun Gallery-DL to authenticate."}]]"#)
                .unwrap_err(),
            "Login required."
        );
        assert_eq!(
            parse_dump_json(r#"[-1, {"message":"gallery-dl failed"}]"#).unwrap_err(),
            "the downloader failed"
        );
        for url in [
            "file:///tmp/a.png",
            "data:image/png;base64,a",
            "ftp://x.test/a.png",
            "--exec=bad",
            "https:example.test",
        ] {
            let body = serde_json::json!([[3, url, {}]]).to_string();
            assert_eq!(parse_dump_json(&body).unwrap_err(), NO_PHOTOS, "{url}");
        }
        assert_eq!(
            parse_dump_json(r#"[[3, "https://example.test/video.mp4", {}]]"#).unwrap_err(),
            NO_PHOTOS
        );
        assert_eq!(parse_dump_json("invalid JSON").unwrap_err(), FAILED);
    }

    #[test]
    fn limits_headers_to_the_actual_image_hosts() {
        let (found, headers) =
            parse_dump_json(r#"[[3, "https://i.pximg.net/x.png", {}]]"#).unwrap();
        let auth = image_auth(&found, headers);
        assert_eq!(auth.allowed_domains, ["i.pximg.net"]);
        assert!(auth.cookies.is_empty());

        let client = super::super::http_client_no_redirect(5, "auto").unwrap();
        for (raw, expected) in [
            (
                "https://i.pximg.net/image.png",
                Some("https://www.pixiv.net/"),
            ),
            ("https://other.i.pximg.net/a.png", None),
            ("https://www.pixiv.net/a.png", None),
            ("http://i.pximg.net/a.png", None),
        ] {
            let url = web_url(raw).unwrap();
            let req = auth
                .apply_to_request(client.get(url.clone()), &url, true)
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(
                req.headers().get("referer").and_then(|h| h.to_str().ok()),
                expected,
                "{raw}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn drains_both_process_pipes_and_times_out_a_hung_extractor() {
        let (status, stdout, stderr) = output(
            Command::new("sh").args(["-c", "printf 'result'; printf 'diagnostic' >&2"]),
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(status.success());
        assert_eq!(stdout, b"result");
        assert_eq!(stderr, b"diagnostic");
        let error = output(
            Command::new("sh").args(["-c", "while :; do :; done"]),
            Duration::from_millis(50),
        )
        .unwrap_err();
        assert_eq!(error, TIMED_OUT);
    }
}
