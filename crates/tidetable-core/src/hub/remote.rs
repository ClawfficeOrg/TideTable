//! A transport adapter only. The server decides eligibility and performs all writes.
use super::*;
use crate::{events::env_get, mutations::add, sys};
use clap::{Arg, ArgAction, Command};
use std::time::Duration;
use url::Url;
type ClientResult<T> = Result<T, String>;

pub fn dispatch() -> Option<u8> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let mut args = args
        .iter()
        .map(|v| v.to_str())
        .collect::<Option<Vec<_>>>()?
        .into_iter();
    let mut explicit = None;
    let mut token = None;
    let verb = loop {
        let s = args.next()?;
        match s {
            "--local" | "serve" | "agents" | "--help" | "-h" | "--version" => return None,
            "--server" => explicit = Some(args.next()?),
            "--token" => token = Some(args.next()?),
            _ if s.starts_with("--server=") => explicit = s.strip_prefix("--server="),
            _ if s.starts_with("--token=") => token = s.strip_prefix("--token="),
            _ => break s,
        }
    };
    let inherited = env_get("SERVER").unwrap_or_default();
    let base = explicit.unwrap_or(&inherited).trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let slug = args.next().unwrap_or_default();
    if explicit.is_none() && Path::new(slug).is_file() {
        return None;
    }
    if matches!(verb, "convert" | "release") {
        println!("Error: `{verb}` has no remote mode; run it against a local checkout (or pass --local).");
        return Some(1);
    }
    let &v = READS
        .iter()
        .chain(WRITES)
        .find(|&&s| s == verb && !matches!(s, "heartbeat" | "base" | "sessions"))?;
    let token = token
        .map(String::from)
        .or_else(|| env_get("TOKEN"))
        .unwrap_or_default();
    Some(
        run(base, token.trim(), slug, v, args.collect()).unwrap_or_else(|e| {
            eprintln!("Error: {e}");
            1
        }),
    )
}

fn options(v: &'static str) -> Command {
    let mut cmd = Command::new(v).arg(Arg::new("json").long("json").action(ArgAction::SetTrue));
    let mut values = vec![];
    let mut flags = vec![];
    if WRITES.contains(&v) || v == "next" {
        values.push("owner")
    }
    if WRITES.contains(&v) && !matches!(v, "add" | "add-phase") {
        cmd = cmd.arg(Arg::new("task").required(true));
        values.push("base");
    }
    if matches!(v, "start" | "done" | "status" | "reset" | "look-defer") {
        values.push("reason");
        flags.push("force")
    }
    if matches!(v, "add" | "edit" | "add-phase") {
        values.extend(["title", "goal", "planned-start", "due", "prereq"]);
        if v != "edit" {
            values.push("phase")
        }
        if v != "add-phase" {
            values.extend([
                "complexity",
                "agent",
                "parallel-group",
                "touches",
                "success",
                "estimate",
            ])
        }
    }
    match v {
        "next" => flags.extend(["no-resume", "disjoint"]),
        "ready" => flags.push("disjoint"),
        "deps" => cmd = cmd.arg(Arg::new("task").required(true)),
        "history" => values.extend(["task", "limit"]),
        "sidebar" => values.extend(["width", "height"]),
        "look-queue" => {
            cmd = cmd.arg(
                Arg::new("verbose")
                    .long("verbose")
                    .short('v')
                    .action(ArgAction::SetTrue),
            )
        }
        "status" => {
            cmd = cmd.arg(Arg::new("status").required(true));
            values.push("moved-to")
        }
        "start" => values.push("lease"),
        "done" => values.push("changelog"),
        "look-defer" => values.push("note"),
        "look-clear" => flags.push("reject"),
        "add-phase" => values.extend(["before", "after"]),
        "move" | "add" => {
            if v == "move" {
                values.push("phase");
            }
            values.extend(["before", "after", "position"]);
            flags.push("next");
        }
        "edit" => {
            values.extend(["tests", "started", "completed"]);
            flags.extend([
                "clear-touches",
                "clear-prereq",
                "clear-success",
                "clear-tests",
                "clear-parallel-group",
                "clear-planned-start",
                "clear-estimate",
                "clear-due",
                "clear-started",
                "clear-completed",
            ])
        }
        _ => {}
    }
    for k in values {
        let mut a = Arg::new(k).long(k);
        if matches!(k, "touches" | "prereq" | "success") {
            a = a.action(ArgAction::Append)
        }
        if matches!(k, "lease" | "limit" | "width" | "height") {
            a = a.allow_negative_numbers(true)
        }
        cmd = cmd.arg(a)
    }
    for k in flags {
        let mut a = Arg::new(k).long(k).action(ArgAction::SetTrue);
        if let Some(field) = k.strip_prefix("clear-") {
            a = a.conflicts_with(field)
        }
        cmd = cmd.arg(a)
    }
    cmd
}

fn run(base: &str, token: &str, slug: &str, v: &'static str, args: Vec<&str>) -> ClientResult<u8> {
    let m = options(v)
        .try_get_matches_from(std::iter::once(v).chain(args))
        .map_err(|e| e.to_string())?;
    let mut url = Url::parse(base).map_err(|_| "invalid server URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("server must be an http(s) URL".into());
    }
    if !token.bytes().all(|b| (32..127).contains(&b)) {
        return Err("invalid bearer token".into());
    }
    let host = url.host_str().unwrap_or_default();
    if url.scheme() == "http"
        && !token.is_empty()
        && !matches!(host, "localhost" | "[::1]")
        && !host.ends_with(".localhost")
        && !host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|i| i.is_loopback())
        && !yes(&json!(env_get("ALLOW_HTTP")))
    {
        eprintln!("Warning: the token goes to {host} over plain http, readable on the way. Use https, or set TIDETABLE_ALLOW_HTTP=1 if this network is trusted.")
    }
    if slug.is_empty() || matches!(slug, "." | "..") {
        return Err("invalid project slug".into());
    }
    url.path_segments_mut()
        .unwrap()
        .pop_if_empty()
        .extend(["api", slug]);
    let post = WRITES.contains(&v);
    let mut data = json!({});
    if post || v == "next" {
        data["owner"] = default_owner().into()
    }
    if post && !matches!(v, "add" | "add-phase") {
        data["host"] = sys::hostname().into()
    }
    for id in m.ids() {
        let name = id.as_str();
        if matches!(name, "json" | "verbose")
            || m.value_source(name) != Some(clap::parser::ValueSource::CommandLine)
        {
            continue;
        }
        let flag = name.strip_prefix("clear-").unwrap_or(name);
        let k = match flag {
            "started" => "started_at".into(),
            "completed" => "completed_at".into(),
            "estimate" => "estimate_minutes".into(),
            "prereq" => "prerequisites".into(),
            "no-resume" => "resume".into(),
            _ => flag.replace('-', "_"),
        };
        data[k] = if name.starts_with("clear-") {
            Value::Null
        } else {
            match name {
                "force" | "reject" | "next" => true.into(),
                "disjoint" => "1".into(),
                "no-resume" => "0".into(),
                "prereq" | "touches" | "success" => {
                    json!(m.get_many::<String>(name).unwrap().collect::<Vec<_>>())
                }
                _ => {
                    let val = m.get_one::<String>(name).unwrap();
                    match name {
                        "planned-start" | "due" | "started" | "completed" => add::when(val)?.into(),
                        "estimate" => add::estimate(val)?.into(),
                        "base" | "lease" => val
                            .parse::<i64>()
                            .map_err(|_| format!("invalid {name}"))?
                            .into(),
                        _ => val.clone().into(),
                    }
                }
            }
        };
    }
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .redirects(0)
        .build();
    let send = |route: &str, body: &Value, write: bool| -> ClientResult<(u16, Value)> {
        let mut target = url.clone();
        target.path_segments_mut().unwrap().push(route);
        if !write {
            for (k, val) in body.as_object().unwrap() {
                target.query_pairs_mut().append_pair(k, &string(val));
            }
        }
        let mut req = agent
            .request(if write { "POST" } else { "GET" }, target.as_str())
            .set("Accept", "application/json");
        if !token.is_empty() {
            req = req.set("Authorization", &format!("Bearer {token}"))
        }
        let res = if write {
            req.send_json(body)
        } else {
            req.call()
        };
        let r = match res {
            Ok(r) | Err(ureq::Error::Status(_, r)) => r,
            Err(_) => return Err("cannot reach hub".into()),
        };
        Ok((
            r.status(),
            r.into_json().map_err(|_| "invalid hub response")?,
        ))
    };
    if post && !matches!(v, "add" | "add-phase") && data["base"].is_null() {
        let (status, reply) = send("base", &json!({}), false)?;
        if status != 200 || !reply["base"].is_u64() {
            return Err(format!(
                "cannot read the hub base for {slug}: {}",
                string(&reply["error"])
            ));
        }
        data["base"] = reply["base"].clone()
    }
    let (status, payload) = send(v, &data, post)?;
    if status >= 400 && payload.get("error").is_some() {
        let mut message = string(&payload["error"]);
        if token.is_empty() && matches!(status, 401 | 403) {
            message.push_str("\nHint: set --token or $TIDETABLE_TOKEN.");
        }
        return Err(message);
    }
    if v == "sidebar" && !m.get_flag("json") {
        print!(
            "{}",
            crate::sidebar::render_sidebar(&payload, string(&data["width"]).parse().unwrap_or(80))
        )
    } else {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap())
    }
    if status == 409 && payload["conflict"] == true {
        eprintln!("Error: conflict: task {} changed on the hub since base {} (now {}); the write was not applied and is on the conflict list (`tidetable conflicts {slug}`).",string(&payload["task"]),payload["base"],payload["current"])
    }
    let empty = v == "ready"
        && ["ready", "in_progress"]
            .iter()
            .all(|k| payload[k].as_array().is_none_or(Vec::is_empty));
    Ok(u8::from(
        status != 200
            || empty
            || v == "validate" && payload["ok"] != true
            || v == "next" && payload["task"].is_null(),
    ))
}
