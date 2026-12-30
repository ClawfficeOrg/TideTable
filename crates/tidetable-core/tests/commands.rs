//! The rules a caller depends on, checked without Python. `parity.rs` covers the rest.

use serde_json::json;
use tidetable_core::agents::Tiers;
use tidetable_core::commands::{deps, next, ready};
use tidetable_core::Todo;

fn todo(tasks: serde_json::Value) -> Todo {
    let data = json!({"phases": [{"id": "1.0", "tasks": tasks}]});
    Todo::from(data.as_object().unwrap().clone())
}

#[test]
fn exit_code_1_means_no_work() {
    let tiers = Tiers::default();
    let idle = todo(json!([{"id": "1.0.1", "status": "done"}]));
    assert_eq!(ready(&idle, &tiers, false).exit_code, 1);
    let answer = next(&idle, &tiers, "me", true, false);
    assert_eq!(answer.exit_code, 1);
    assert_eq!(answer.json, json!({"task": null, "blocked": []}));

    let busy = todo(json!([{"id": "1.0.1", "status": "pending"}]));
    assert_eq!(ready(&busy, &tiers, false).exit_code, 0);
    assert_eq!(next(&busy, &tiers, "me", true, false).exit_code, 0);
    assert_eq!(deps(&busy, "9.9.9").exit_code, 1);
}

#[test]
fn a_live_claim_is_never_handed_to_someone_else() {
    let held = todo(json!([
        {"id": "1.0.1", "status": "in_progress", "claimed_by": "a", "touches": ["src/"],
         "lease_expires_at": "2999-01-01T00:00:00Z"},
        {"id": "1.0.2", "status": "pending", "touches": ["src/main.rs"]},
        {"id": "1.0.3", "status": "pending", "touches": ["docs/"]},
    ]));
    let given = |owner, disjoint| {
        next(&held, &Tiers::default(), owner, true, disjoint).json["task"]["id"].clone()
    };
    assert_eq!(given("a", false), "1.0.1");
    assert_eq!(given("b", false), "1.0.2");
    assert_eq!(
        given("b", true),
        "1.0.3",
        "1.0.1 owns src/ until it is finished"
    );
}
