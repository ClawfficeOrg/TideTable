use super::Outcome;
use crate::{
    agents::Tiers,
    schedule::{default_owner, find_task},
    utc_now, Result, Todo,
};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use clap::Args;
use serde_json::{json, Value};
use std::path::Path;

#[derive(Debug, Args)]
pub(super) struct Fields {
    #[arg(long)]
    pub(super) phase: String,
    #[arg(long)]
    pub(super) title: String,
    #[arg(long, default_value = "")]
    pub(super) goal: String,
    #[arg(long)]
    pub(super) prereq: Vec<String>,
    #[arg(long,value_parser=when)]
    pub(super) planned_start: Option<String>,
    #[arg(long,value_parser=when)]
    pub(super) due: Option<String>,
}

#[derive(Debug, Args)]
pub(super) struct NewTask {
    #[command(flatten)]
    pub(super) fields: Fields,
    #[arg(long,default_value="Medium",value_parser=["Low","Medium","High","Very High"])]
    pub(super) complexity: String,
    #[arg(long,value_parser=["basic_dev_agent","mid_dev_agent","pro_dev_agent","flagship"])]
    pub(super) agent: Option<String>,
    #[arg(long)]
    pub(super) parallel_group: Option<String>,
    #[arg(long)]
    pub(super) touches: Vec<String>,
    #[arg(long)]
    pub(super) success: Vec<String>,
    #[arg(long,value_parser=estimate)]
    pub(super) estimate: Option<u32>,
}

#[derive(Debug, Args)]
pub(super) struct NewPhase {
    #[command(flatten)]
    pub(super) fields: Fields,
    #[arg(long)]
    pub(super) after: Option<String>,
    #[arg(long)]
    pub(super) before: Option<String>,
}

pub(crate) fn when(s: &str) -> std::result::Result<String, String> {
    let s = s.trim();
    if s.len() == 10 && NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok() && !s.starts_with("0000") {
        return Ok(s.into());
    }
    let text = s.replace(' ', "T");
    let err = || format!("'{s}' is not a date (2026-12-30) or a time (2026-12-30T14:00)");
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(dt) = DateTime::parse_from_str(&text, &format!("{fmt}%#z")) {
            return Ok(dt.to_utc().to_rfc3339_opts(SecondsFormat::Secs, true));
        }
        if let Ok(dt) = NaiveDateTime::parse_from_str(&text, fmt) {
            let local = Local.from_local_datetime(&dt).earliest().ok_or_else(err)?;
            return Ok(local
                .with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Secs, true));
        }
    }
    Err(err())
}

pub(crate) fn estimate(s: &str) -> std::result::Result<u32, String> {
    let text = s.trim().to_lowercase().replace(' ', "");
    let err = || format!("'{s}' is not a duration (90m, 2h, 1h30m)");
    let digits = |v: &str| (1..=6).contains(&v.len()) && v.bytes().all(|c| c.is_ascii_digit());
    let (hours, minutes) = if let Some((h, m)) = text.split_once('h') {
        if !h
            .split_once('.')
            .map_or_else(|| digits(h), |(a, b)| digits(a) && digits(b))
        {
            return Err(err());
        }
        (
            (h.parse::<f64>().map_err(|_| err())? * 60.).round_ties_even() as u32,
            m,
        )
    } else {
        (0, text.as_str())
    };
    let total = if minutes.is_empty() {
        hours
    } else {
        let m = minutes.strip_suffix('m').unwrap_or(minutes);
        if !digits(m) {
            return Err(err());
        }
        hours + m.parse::<u32>().map_err(|_| err())?
    };
    (total > 0).then_some(total).ok_or_else(err)
}

fn schedule(item: &mut Value, fields: &Fields, minutes: Option<u32>) {
    if let Some(start) = &fields.planned_start {
        item["planned_start"] = json!(start);
    }
    if let Some(n) = minutes {
        item["estimate_minutes"] = json!(n);
    }
    if let Some(due) = &fields.due {
        item["due"] = json!(due);
    }
}

impl NewTask {
    pub(super) fn apply(&self, todo: &mut Todo, path: &Path) -> Result<Outcome> {
        let fields = &self.fields;
        let tiers = Tiers::resolve(todo, path)?;
        for dep in &fields.prereq {
            if find_task(todo, dep).is_none() {
                return Ok(Outcome::refuse(format!(
                    "prerequisite {dep} does not exist"
                )));
            }
        }
        let pid = &fields.phase;
        let Some(phase) = todo
            .data_mut()
            .get_mut("phases")
            .and_then(Value::as_array_mut)
            .and_then(|ps| ps.iter_mut().find(|p| p["id"] == *pid))
        else {
            return Ok(Outcome::refuse(format!("phase {pid} not found")));
        };
        let tasks = phase
            .as_object_mut()
            .unwrap()
            .entry("tasks")
            .or_insert_with(|| json!([]));
        let Some(tasks) = tasks.as_array_mut() else {
            return Ok(Outcome::refuse(format!("invalid tasks in phase {pid}")));
        };
        let last = tasks
            .iter()
            .filter_map(|t| t["id"].as_str()?.rsplit('.').next()?.parse::<u128>().ok())
            .max()
            .unwrap_or(0);
        let Some(next) = last.checked_add(1) else {
            return Ok(Outcome::refuse("task sequence out of range"));
        };
        let id = format!("{pid}.{next}");
        let agent = self
            .agent
            .as_deref()
            .unwrap_or_else(|| tiers.tier_for_complexity(&self.complexity));
        let now = utc_now();
        let mut task = json!({"id":id,"title":fields.title,"status":"pending","goal":fields.goal,
            "touches":self.touches,"success":self.success,"prerequisites":fields.prereq,
            "complexity":self.complexity,"agent":agent,"created_at":now,"updated_at":now});
        if let Some(group) = self.parallel_group.as_ref().filter(|s| !s.is_empty()) {
            task["parallel_group"] = json!(group);
        }
        schedule(&mut task, fields, self.estimate);
        tasks.push(task);
        let derived = if self.agent.is_none() {
            format!(" (tier {agent} from complexity {})", self.complexity)
        } else {
            String::new()
        };
        Ok(Outcome::changed(
            format!("✓ Added task {id} — {}{derived}", fields.title),
            json!({"event":"add","task":id,"owner":default_owner(),"to":"pending","complexity":self.complexity,"agent":agent}),
        ))
    }
}

impl NewPhase {
    pub(super) fn refusal(&self) -> Option<String> {
        let fields = &self.fields;
        let id = &fields.phase;
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
        if !id
            .split_once('.')
            .is_some_and(|(a, b)| digits(a) && digits(b))
        {
            return Some(format!(
                "invalid phase id {id} (want MAJOR.MINOR, e.g. 7.2)"
            ));
        }
        if self.after.is_some() && self.before.is_some() {
            return Some("--after and --before are mutually exclusive".into());
        }
        if fields.prereq.contains(id) {
            return Some(format!("phase {id} cannot require itself"));
        }
        None
    }

    pub(super) fn apply(&self, todo: &mut Todo) -> Outcome {
        let fields = &self.fields;
        let id = &fields.phase;
        let Some(phases) = todo
            .data_mut()
            .entry("phases")
            .or_insert_with(|| json!([]))
            .as_array_mut()
        else {
            return Outcome::refuse("invalid phases");
        };
        let position = |name: &str| phases.iter().position(|p| p["id"] == name);
        if position(id).is_some() {
            return Outcome::refuse(format!("phase {id} already exists"));
        }
        for dep in &fields.prereq {
            if position(dep).is_none() {
                return Outcome::refuse(format!("prerequisite phase {dep} does not exist"));
            }
        }
        let (index, suffix) = if let Some(anchor) = self.after.as_ref().or(self.before.as_ref()) {
            let Some(i) = position(anchor) else {
                return Outcome::refuse(format!("anchor phase {anchor} not found"));
            };
            if self.after.is_some() {
                (i + 1, format!(" after {anchor}"))
            } else {
                (i, format!(" before {anchor}"))
            }
        } else {
            (phases.len(), String::new())
        };
        let mut phase = json!({"id":id,"title":fields.title,"goal":fields.goal,"tasks":[]});
        if !fields.prereq.is_empty() {
            phase["prerequisites"] = json!(fields.prereq);
        }
        schedule(&mut phase, fields, None);
        phases.insert(index, phase);
        Outcome::changed(
            format!("✓ Added phase {id} — {}{suffix}", fields.title),
            json!({"event":"add-phase","phase":id,"owner":default_owner(),"title":fields.title}),
        )
    }
}
