//! Which model each agent runs and how hard it thinks: chosen in this conversation
//! (`/model`, `/effort`), in the config (`model`, `effort`), or its CLI's own default.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// A model and its effort; "" = not chosen, the CLI decides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effort: String,
}

impl Choice {
    pub fn new(model: &str, effort: &str) -> Self {
        Self {
            model: model.trim().into(),
            effort: effort.trim().into(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.model.is_empty() && self.effort.is_empty()
    }

    /// What is set here, and the rest from `under`.
    pub fn over(&self, under: &Choice) -> Choice {
        Choice {
            model: or(&self.model, &under.model),
            effort: or(&self.effort, &under.effort),
        }
    }

    /// "claude-opus-5-6 · high effort", for people.
    pub fn label(&self) -> String {
        let model = if self.model.is_empty() {
            "its default model"
        } else {
            &self.model
        };
        if self.effort.is_empty() {
            model.to_string()
        } else {
            format!("{model} · {} effort", self.effort)
        }
    }
}

fn or(a: &str, b: &str) -> String {
    if a.is_empty() { b } else { a }.to_string()
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn json(p: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

/// What Claude Code uses where nothing is passed: its settings, in `dir` or the user's.
/// `model`: the one chosen ("": its own); the effort is that model's.
pub fn claude_default(dir: Option<&Path>, model: &str) -> Choice {
    let dir = dir
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from))
        .or_else(|| home().map(|h| h.join(".claude")));
    let Some(s) = dir.and_then(|d| json(&d.join("settings.json"))) else {
        return Choice::default();
    };
    let model = or(model, s["model"].as_str().unwrap_or_default());
    let mut effort = s["effortLevel"].as_str().unwrap_or_default().to_string();
    if effort.is_empty() && !model.is_empty() {
        // Per model: keyed by full ids, while `model` may be an alias ("opus").
        if let Some(m) = s["modelSettings"].as_object() {
            let mut keys: Vec<_> = m.keys().filter(|k| k.contains(&model)).collect();
            keys.sort();
            if let Some(k) = keys.last() {
                effort = m[*k]["effortLevel"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
            }
        }
    }
    Choice { model, effort }
}

fn codex_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join(".codex")))
}

/// What Codex uses where nothing is passed: its config, else the first model it offers.
/// `model`: the one chosen ("": its own); the effort is that model's.
pub fn codex_default(model: &str) -> Choice {
    let Some(dir) = codex_home() else {
        return Choice::default();
    };
    let conf: toml::Table = std::fs::read_to_string(dir.join("config.toml"))
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or_default();
    let get = |k: &str| conf.get(k).and_then(|v| v.as_str()).unwrap_or_default();
    let mut c = Choice::new(get("model"), get("model_reasoning_effort"));
    if !model.is_empty() && model != c.model {
        c = Choice::new(model, "");
    }
    if let Some(cache) = json(&dir.join("models_cache.json")) {
        let models = cache["models"].as_array().cloned().unwrap_or_default();
        let pick = if c.model.is_empty() {
            models
                .iter()
                .min_by_key(|m| m["priority"].as_i64().unwrap_or(i64::MAX))
        } else {
            models.iter().find(|m| m["slug"] == c.model.as_str())
        };
        if let Some(m) = pick {
            if c.model.is_empty() {
                c.model = m["slug"].as_str().unwrap_or_default().into();
            }
            if c.effort.is_empty() {
                c.effort = m["default_reasoning_level"]
                    .as_str()
                    .unwrap_or_default()
                    .into();
            }
        }
    }
    c
}

/// The model and effort a Codex thread ran with, from the session file Codex keeps.
pub fn codex_used(thread: &str) -> Choice {
    codex_home()
        .map(|d| codex_used_in(&d.join("sessions"), thread))
        .unwrap_or_default()
}

fn codex_used_in(sessions: &Path, thread: &str) -> Choice {
    // sessions/YYYY/MM/DD/rollout-…-<thread>.jsonl; the newest days first.
    let sorted = |p: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        v.sort();
        v.reverse();
        v
    };
    let suffix = format!("{thread}.jsonl");
    let mut days = vec![];
    for y in sorted(sessions).into_iter().take(2) {
        for m in sorted(&y).into_iter().take(2) {
            days.extend(sorted(&m).into_iter().take(3));
        }
    }
    let Some(file) = days
        .iter()
        .take(4)
        .flat_map(|d| sorted(d))
        .find(|f| f.to_string_lossy().ends_with(&suffix))
    else {
        return Choice::default();
    };
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut c = Choice::default();
    // codex-cli 0.180.0: the model in each `turn_context`, the effort in a
    // `configuration_update`. The last of each counts.
    for v in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        let p = &v["payload"];
        if v["type"] == "turn_context" {
            c = Choice::new(p["model"].as_str().unwrap_or_default(), "").over(&c);
        } else if p["type"] == "configuration_update" {
            c = Choice::new("", p["reasoning"]["effort"].as_str().unwrap_or_default()).over(&c);
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_reads_well_and_layers() {
        assert_eq!(Choice::default().label(), "its default model");
        let c = Choice::new("gpt-6.3-astra", "low");
        assert_eq!(c.label(), "gpt-6.3-astra · low effort");
        assert_eq!(
            Choice::new("", "high").over(&c),
            Choice::new("gpt-6.3-astra", "high")
        );
    }

    #[test]
    fn defaults_come_from_each_clis_own_files() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("settings.json"),
            r#"{"model":"opus","modelSettings":{"claude-opus-5-5":{"effortLevel":"high"},
                "claude-sonnet-5-5":{"effortLevel":"medium"}}}"#,
        )
        .unwrap();
        assert_eq!(
            claude_default(Some(d.path()), ""),
            Choice::new("opus", "high")
        );
        // Another model chosen: its own effort, not the default model's.
        assert_eq!(
            claude_default(Some(d.path()), "sonnet"),
            Choice::new("sonnet", "medium")
        );

        let day = d.path().join("sessions/2026/12/30");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join("rollout-2026-12-30T02-08-17-abc.jsonl"),
            "{\"type\":\"session_meta\"}\n\
             {\"type\":\"response_item\",\"payload\":{\"type\":\"configuration_update\",\"reasoning\":{\"effort\":\"low\"}}}\n\
             {\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-6.3-astra\"}}\n\
             {\"type\":\"response_item\",\"payload\":{\"type\":\"configuration_update\",\"reasoning\":{\"effort\":\"high\"}}}\n",
        )
        .unwrap();
        assert_eq!(
            codex_used_in(&d.path().join("sessions"), "abc"),
            Choice::new("gpt-6.3-astra", "high")
        );
        assert!(codex_used_in(&d.path().join("sessions"), "zzz").is_empty());
    }
}
