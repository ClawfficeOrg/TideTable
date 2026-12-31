//! A byte cursor per file keeps equal timestamps and interleaved projects resumable.
use super::*;
use std::{
    collections::BTreeMap,
    convert::Infallible,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    time::{Duration, Instant},
};
type Cursor = BTreeMap<String, u64>;
fn parse(raw: &str) -> Cursor {
    raw.split(',')
        .filter_map(|pair| {
            let (s, n) = pair.trim().rsplit_once(':')?;
            if s.is_empty() || n.len() >= 19 || !n.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let decoded = url::form_urlencoded::parse(s.replace('+', "%2B").as_bytes())
                .next()?
                .0
                .into_owned();
            Some((decoded, n.parse().ok()?))
        })
        .collect()
}

fn cursor_id(c: &Cursor) -> String {
    c.iter()
        .map(|(s, n)| {
            format!(
                "{}:{n}",
                url::form_urlencoded::byte_serialize(s.as_bytes())
                    .collect::<String>()
                    .replace('+', "%20")
                    .replace("%7E", "~")
                    .replace('*', "%2A")
            )
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn tail(path: &Path, offset: &mut u64) -> io::Result<Vec<(Value, u64)>> {
    let mut file = File::open(events::events_path(path))?;
    let size = file.metadata()?.len();
    if size == *offset {
        return Ok(vec![]);
    }
    if *offset > size {
        *offset = 0
    }
    if *offset > 0 {
        file.seek(SeekFrom::Start(*offset - 1))?;
        let mut b = [0];
        file.read_exact(&mut b)?;
        if b[0] != b'\n' {
            *offset = 0
        }
    }
    file.seek(SeekFrom::Start(*offset))?;
    let mut raw = vec![];
    file.take(size - *offset).read_to_end(&mut raw)?;
    let mut out = vec![];
    for line in raw.split_inclusive(|b| *b == b'\n') {
        if !line.ends_with(b"\n") {
            break;
        }
        *offset += line.len() as u64;
        if let Ok(v @ Value::Object(_)) = serde_json::from_slice(line) {
            out.push((v, *offset))
        }
    }
    Ok(out)
}

struct Subscription {
    hub: Arc<Hub>,
    headers: HeaderMap,
    target: String,
    wanted: Option<Vec<String>>,
    cursor: Cursor,
}

impl Subscription {
    fn check_access(&self) -> Api<()> {
        let user = auth::authorize(&self.hub, &self.headers, "", false, &self.target)?;
        match &self.wanted {
            Some(slugs) if slugs.iter().all(|s| user.visible(s)) => Ok(()),
            None if user.slugs.is_none() => Ok(()),
            _ => Err(auth::forbidden()),
        }
    }

    fn poll(&mut self) -> Api<Vec<String>> {
        let _guard = WRITER.read().map_err(internal)?;
        self.check_access()?;
        let mut current = Cursor::new();
        let mut rows = vec![];
        for project in self.hub.projects()? {
            let Some(slug) = project["slug"].as_str() else {
                continue;
            };
            if self
                .wanted
                .as_ref()
                .is_some_and(|w| !w.iter().any(|s| s == slug))
            {
                continue;
            }
            let pos = self.cursor.entry(slug.into()).or_default();
            current.insert(slug.to_owned(), *pos);
            let Some(path) = resolve(&self.hub.registry, &project) else {
                continue;
            };
            let mut latest = String::new();
            for (mut event, end) in tail(&path, pos).unwrap_or_default() {
                latest = latest.max(string(&event["at"]));
                event["slug"] = slug.into();
                rows.push((latest.clone(), slug.to_owned(), event, end));
            }
        }
        self.cursor.retain(|s, _| current.contains_key(s));
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(rows
            .into_iter()
            .map(|(_, s, event, end)| {
                current.insert(s, end);
                format!("id: {}\ndata: {event}\n\n", cursor_id(&current))
            })
            .collect())
    }
}

pub(super) fn open(
    hub: Arc<Hub>,
    headers: HeaderMap,
    q: Value,
    user: auth::User,
    target: String,
) -> Api<Response> {
    let wanted = text(&q, &["slugs", "slug"])
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty())
        .or_else(|| user.slugs.clone());
    if let Some(w) = &wanted {
        if w.is_empty() || w.iter().any(|s| !user.visible(s)) {
            return Err(auth::forbidden());
        }
        if !hub
            .projects()?
            .iter()
            .any(|p| w.iter().any(|s| p["slug"] == *s))
        {
            return Err(error(404, format!("unknown slugs: {}", w.join(","))));
        }
    }
    let since = text(&q, &["since"])
        .or_else(|| Some(headers.get("last-event-id")?.to_str().ok()?.into()))
        .unwrap_or_default();
    let mut sub = Subscription {
        hub,
        headers,
        target,
        wanted,
        cursor: parse(&since),
    };
    let stream = async_stream::stream! {
        let mut beat = Instant::now();
        loop {
            let result = tokio::task::spawn_blocking(move || {
                let rows = sub.poll();
                (sub, rows)
            }).await;
            let Ok((next, Ok(frames))) = result else { break };
            sub = next;
            for frame in frames {
                // A slow reader can outlive its grant or proof mid-replay.
                let checked = tokio::task::spawn_blocking(move || {
                    let allowed = sub.check_access();
                    (sub, allowed)
                }).await;
                let Ok((next, Ok(()))) = checked else { return };
                sub = next;
                yield Ok::<_, Infallible>(frame);
            }
            if beat.elapsed() >= Duration::from_secs(15) {
                yield Ok(": heartbeat\n\n".into());
                beat = Instant::now();
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    Ok((
        [
            ("content-type", "text/event-stream"),
            ("cache-control", "no-cache"),
            ("x-accel-buffering", "no"),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}
