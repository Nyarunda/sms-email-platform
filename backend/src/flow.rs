//! Flows: the engine behind USSD menus and surveys.
//!
//! A flow is a small graph of screens ("nodes") a company builds as JSON:
//!
//! ```json
//! { "start": "home",
//!   "nodes": {
//!     "home":  { "type": "menu", "text": "Welcome to Acme",
//!                "save_as": "choice",
//!                "options": [ { "label": "Check balance", "next": "phone" },
//!                             { "label": "Talk to us",    "next": "bye" } ] },
//!     "phone": { "type": "input", "text": "Your account number?",
//!                "save_as": "account", "kind": "number", "next": "bye",
//!                "branches": [ { "when": { "op": "lt", "value": 100 }, "next": "old" } ] },
//!     "old":   { "type": "end", "text": "Old accounts: call 0700 000 000." },
//!     "bye":   { "type": "end", "text": "Thanks {{account}}!" } } }
//! ```
//!
//! NODE TYPES
//! - `menu`: numbered options; the person answers 1, 2, 3... `save_as`
//!   (optional) records the chosen option's `value` (or its label).
//! - `input`: free text, a number, a phone number or a 1-5 rating, saved as
//!   `save_as`. `branches` are checked in order and the first match decides
//!   where to go (CONDITIONAL QUESTIONS); otherwise `next`. A branch may test
//!   an EARLIER answer with `"var": "choice"` instead of this one.
//! - `end`: the last screen.
//!
//! `{{name}}` in any text is replaced by that answer.
//!
//! This file is pure logic (no database), so the simulator, USSD and SMS
//! surveys all behave identically and it's easy to test.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Most screens a flow may have.
pub const MAX_NODES: usize = 100;
/// A session that goes round in circles stops after this many answers.
pub const MAX_STEPS: i32 = 60;
/// USSD screens hold at most 182 characters.
pub const USSD_SCREEN: usize = 182;
/// SMS surveys: keep each question to three SMS parts.
pub const SMS_SCREEN: usize = 459;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Flow {
    pub start: String,
    pub nodes: HashMap<String, Node>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Node {
    Menu {
        text: String,
        options: Vec<MenuOption>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_as: Option<String>,
    },
    Input {
        text: String,
        save_as: String,
        #[serde(default)]
        kind: InputKind,
        next: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        branches: Vec<Branch>,
    },
    End {
        text: String,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MenuOption {
    pub label: String,
    pub next: String,
    /// What `save_as` records (default: the label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    #[default]
    Text,
    Number,
    Phone,
    /// 1 to 5.
    Rating,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Branch {
    pub when: Condition,
    /// Test this earlier answer instead of the one just given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub var: Option<String>,
    pub next: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition {
    /// Same text, ignoring case and surrounding spaces.
    Eq {
        value: String,
    },
    /// Any of these (ignoring case).
    In {
        values: Vec<String>,
    },
    /// Contains this text (ignoring case).
    Contains {
        value: String,
    },
    Lt {
        value: f64,
    },
    Gt {
        value: f64,
    },
    /// min <= answer <= max
    Between {
        min: f64,
        max: f64,
    },
}

impl Condition {
    pub fn matches(&self, answer: &str) -> bool {
        let answer = answer.trim();
        let number = answer.parse::<f64>().ok();
        match self {
            Condition::Eq { value } => answer.eq_ignore_ascii_case(value.trim()),
            Condition::In { values } => {
                values.iter().any(|v| answer.eq_ignore_ascii_case(v.trim()))
            }
            Condition::Contains { value } => {
                answer.to_lowercase().contains(&value.trim().to_lowercase())
            }
            Condition::Lt { value } => number.is_some_and(|n| n < *value),
            Condition::Gt { value } => number.is_some_and(|n| n > *value),
            Condition::Between { min, max } => number.is_some_and(|n| n >= *min && n <= *max),
        }
    }
}

/// Where one person is in a flow. Stored per session (and, for the
/// simulator, sent back and forth).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub node: String,
    #[serde(default)]
    pub answers: BTreeMap<String, String>,
    #[serde(default)]
    pub steps: i32,
}

/// What to show the person.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Screen {
    pub text: String,
    /// The session is over (USSD: "END", otherwise "CON").
    pub end: bool,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Fills `{{name}}` with answers; unknown names become empty.
pub fn fill(text: &str, answers: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find("}}") {
            Some(end) => {
                let name = after[..end].trim();
                if let Some(value) = answers.get(name) {
                    out.push_str(value);
                }
                rest = &after[end + 2..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn cut(text: String, max: usize) -> String {
    if text.chars().count() <= max {
        text
    } else {
        text.chars().take(max).collect()
    }
}

impl Flow {
    /// Reads and checks a flow. `screen_limit` is USSD_SCREEN or SMS_SCREEN.
    /// Reports the first problem in words a person can fix.
    pub fn parse(definition: &Value, screen_limit: usize) -> Result<Flow, String> {
        let flow: Flow = serde_json::from_value(definition.clone()).map_err(|e| e.to_string())?;
        if flow.nodes.is_empty() || flow.nodes.len() > MAX_NODES {
            return Err(format!("a flow has 1-{MAX_NODES} nodes"));
        }
        if !flow.nodes.contains_key(&flow.start) {
            return Err(format!("start node \"{}\" doesn't exist", flow.start));
        }
        let exists = |from: &str, to: &str| -> Result<(), String> {
            if flow.nodes.contains_key(to) {
                Ok(())
            } else {
                Err(format!(
                    "node \"{from}\" goes to \"{to}\", which doesn't exist"
                ))
            }
        };
        let name_ok = |from: &str, name: &str| -> Result<(), String> {
            if valid_id(name) {
                Ok(())
            } else {
                Err(format!(
                    "node \"{from}\": save_as/var must be 1-40 lower-case letters, digits or _"
                ))
            }
        };
        let mut has_end = false;
        for (id, node) in &flow.nodes {
            if !valid_id(id) {
                return Err(format!(
                    "node id \"{id}\" must be 1-40 lower-case letters, digits or _"
                ));
            }
            let text = match node {
                Node::Menu { text, .. } | Node::Input { text, .. } | Node::End { text } => text,
            };
            if text.trim().is_empty() {
                return Err(format!("node \"{id}\" has no text"));
            }
            match node {
                Node::Menu {
                    options, save_as, ..
                } => {
                    if options.is_empty() || options.len() > 9 {
                        return Err(format!("menu \"{id}\" needs 1-9 options"));
                    }
                    for option in options {
                        if option.label.trim().is_empty() {
                            return Err(format!("menu \"{id}\" has an option with no label"));
                        }
                        exists(id, &option.next)?;
                    }
                    if let Some(name) = save_as {
                        name_ok(id, name)?;
                    }
                }
                Node::Input {
                    save_as,
                    next,
                    branches,
                    ..
                } => {
                    name_ok(id, save_as)?;
                    exists(id, next)?;
                    if branches.len() > 20 {
                        return Err(format!("node \"{id}\" has more than 20 branches"));
                    }
                    for branch in branches {
                        exists(id, &branch.next)?;
                        if let Some(var) = &branch.var {
                            name_ok(id, var)?;
                        }
                    }
                }
                Node::End { .. } => has_end = true,
            }
            // The screen without answers filled in must fit.
            let length = screen_text(node).chars().count();
            if length > screen_limit {
                return Err(format!(
                    "node \"{id}\" is {length} characters with its options; the limit is {screen_limit}"
                ));
            }
        }
        if !has_end {
            return Err("a flow needs at least one end node".into());
        }
        // Every node should be reachable (catches typos in a big flow).
        let mut seen = HashSet::new();
        let mut todo = vec![flow.start.as_str()];
        while let Some(id) = todo.pop() {
            if !seen.insert(id) {
                continue;
            }
            match &flow.nodes[id] {
                Node::Menu { options, .. } => todo.extend(options.iter().map(|o| o.next.as_str())),
                Node::Input { next, branches, .. } => {
                    todo.push(next);
                    todo.extend(branches.iter().map(|b| b.next.as_str()));
                }
                Node::End { .. } => {}
            }
        }
        if let Some(lost) = flow.nodes.keys().find(|id| !seen.contains(id.as_str())) {
            return Err(format!("node \"{lost}\" can't be reached from the start"));
        }
        Ok(flow)
    }

    /// A new session at the start, and its first screen.
    pub fn begin(&self, limit: usize) -> (Session, Screen) {
        let session = Session {
            node: self.start.clone(),
            ..Session::default()
        };
        let screen = self.screen(&session, limit);
        (session, screen)
    }

    /// The screen for where the session is now.
    pub fn screen(&self, session: &Session, limit: usize) -> Screen {
        match self.nodes.get(&session.node) {
            Some(node) => Screen {
                text: cut(fill(&screen_text(node), &session.answers), limit),
                end: matches!(node, Node::End { .. }),
            },
            None => Screen {
                text: "This service has changed. Please start again.".into(),
                end: true,
            },
        }
    }

    /// Applies one answer and returns the next screen. A wrong answer
    /// shows the same screen again with a hint.
    pub fn step(&self, session: &mut Session, input: &str, limit: usize) -> Screen {
        let Some(node) = self.nodes.get(&session.node) else {
            return self.screen(session, limit);
        };
        if session.steps >= MAX_STEPS {
            return Screen {
                text: "Session ended. Please start again.".into(),
                end: true,
            };
        }
        let input = input.trim();
        let retry = |hint: &str| {
            let again = self.screen(session, limit.saturating_sub(hint.len() + 1));
            Screen {
                text: format!("{hint}\n{}", again.text),
                end: false,
            }
        };
        match node {
            Node::End { .. } => return self.screen(session, limit),
            Node::Menu {
                options, save_as, ..
            } => {
                let chosen = input
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|i| options.get(i));
                let Some(option) = chosen else {
                    return retry("Invalid choice.");
                };
                if let Some(name) = save_as {
                    let value = option.value.clone().unwrap_or_else(|| option.label.clone());
                    session.answers.insert(name.clone(), value);
                }
                session.node = option.next.clone();
            }
            Node::Input {
                save_as,
                kind,
                next,
                branches,
                ..
            } => {
                let value = match kind {
                    InputKind::Text if !input.is_empty() && input.chars().count() <= 160 => {
                        input.to_string()
                    }
                    InputKind::Text => {
                        return retry("Please type an answer (up to 160 characters).")
                    }
                    InputKind::Number => match input.replace(',', "").parse::<f64>() {
                        Ok(n) if n.is_finite() => input.replace(',', ""),
                        _ => return retry("Please enter a number."),
                    },
                    InputKind::Phone => match crate::validation::normalize_phone(input) {
                        Some(phone) => phone,
                        None => return retry("Please enter a phone number like +254712345678."),
                    },
                    InputKind::Rating => match input.parse::<u8>() {
                        Ok(n @ 1..=5) => n.to_string(),
                        _ => return retry("Please enter 1 to 5."),
                    },
                };
                session.answers.insert(save_as.clone(), value);
                let target = branches
                    .iter()
                    .find(|b| {
                        let tested = b.var.as_deref().unwrap_or(save_as);
                        session
                            .answers
                            .get(tested)
                            .is_some_and(|answer| b.when.matches(answer))
                    })
                    .map(|b| &b.next)
                    .unwrap_or(next);
                session.node = target.clone();
            }
        }
        session.steps += 1;
        self.screen(session, limit)
    }
}

/// A node's screen before answers are filled in (menus list their options).
fn screen_text(node: &Node) -> String {
    match node {
        Node::Menu { text, options, .. } => {
            let mut out = text.trim().to_string();
            for (i, option) in options.iter().enumerate() {
                out.push_str(&format!("\n{}. {}", i + 1, option.label.trim()));
            }
            out
        }
        Node::Input { text, .. } | Node::End { text } => text.trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!({ "start": "home", "nodes": {
            "home":  { "type": "menu", "text": "Welcome", "save_as": "choice", "options": [
                        { "label": "Survey", "next": "age", "value": "survey" },
                        { "label": "Quit", "next": "bye" } ] },
            "age":   { "type": "input", "text": "Your age?", "save_as": "age", "kind": "number",
                       "next": "rate", "branches": [ { "when": { "op": "lt", "value": 18 }, "next": "young" } ] },
            "rate":  { "type": "input", "text": "Rate us 1-5", "save_as": "rating", "kind": "rating",
                       "next": "bye", "branches": [ { "when": { "op": "eq", "value": "survey" }, "var": "choice", "next": "thanks" } ] },
            "young": { "type": "end", "text": "Sorry, adults only." },
            "thanks":{ "type": "end", "text": "Thanks! You rated us {{rating}}." },
            "bye":   { "type": "end", "text": "Bye" } } })
    }

    #[test]
    fn walks_a_flow_with_conditions() {
        let flow = Flow::parse(&sample(), USSD_SCREEN).unwrap();
        let (mut s, screen) = flow.begin(USSD_SCREEN);
        assert_eq!(screen.text, "Welcome\n1. Survey\n2. Quit");
        assert!(!screen.end);

        let again = flow.step(&mut s, "7", USSD_SCREEN);
        assert!(again.text.starts_with("Invalid choice.\nWelcome"));
        assert_eq!(s.node, "home");

        assert_eq!(flow.step(&mut s, "1", USSD_SCREEN).text, "Your age?");
        assert_eq!(s.answers["choice"], "survey");
        assert!(flow
            .step(&mut s, "abc", USSD_SCREEN)
            .text
            .starts_with("Please enter a number."));
        assert_eq!(flow.step(&mut s, "30", USSD_SCREEN).text, "Rate us 1-5");
        assert!(flow
            .step(&mut s, "9", USSD_SCREEN)
            .text
            .starts_with("Please enter 1 to 5."));
        let last = flow.step(&mut s, "4", USSD_SCREEN);
        // The branch tested the EARLIER answer "choice".
        assert_eq!(
            last,
            Screen {
                text: "Thanks! You rated us 4.".into(),
                end: true
            }
        );

        // Under 18 goes elsewhere.
        let (mut s, _) = flow.begin(USSD_SCREEN);
        flow.step(&mut s, "1", USSD_SCREEN);
        assert_eq!(
            flow.step(&mut s, "12", USSD_SCREEN).text,
            "Sorry, adults only."
        );
    }

    #[test]
    fn rejects_broken_flows() {
        let cases = [
            (json!({ "start": "x", "nodes": {} }), "1-100 nodes"),
            (
                json!({ "start": "x", "nodes": { "a": { "type": "end", "text": "hi" } } }),
                "doesn't exist",
            ),
            (
                json!({ "start": "a", "nodes": { "a": { "type": "menu", "text": "m", "options": [ { "label": "x", "next": "zz" } ] } } }),
                "\"zz\"",
            ),
            (
                json!({ "start": "a", "nodes": { "a": { "type": "menu", "text": "m", "options": [ { "label": "x", "next": "a" } ] } } }),
                "end node",
            ),
            (
                json!({ "start": "a", "nodes": { "a": { "type": "end", "text": "x" }, "b": { "type": "end", "text": "y" } } }),
                "can't be reached",
            ),
            (
                json!({ "start": "A", "nodes": { "A": { "type": "end", "text": "x" } } }),
                "lower-case",
            ),
            (
                json!({ "start": "a", "nodes": { "a": { "type": "end", "text": "x".repeat(200) } } }),
                "limit is 182",
            ),
            (
                json!({ "start": "a", "nodes": { "a": { "type": "jump" } } }),
                "unknown variant",
            ),
        ];
        for (definition, problem) in cases {
            let err = Flow::parse(&definition, USSD_SCREEN).unwrap_err();
            assert!(err.contains(problem), "{err} should mention {problem}");
        }
        assert!(Flow::parse(&sample(), USSD_SCREEN).is_ok());
    }

    #[test]
    fn loops_stop_eventually() {
        let flow = Flow::parse(
            &json!({ "start": "a", "nodes": {
                "a": { "type": "menu", "text": "m", "options": [ { "label": "again", "next": "a" }, { "label": "end", "next": "e" } ] },
                "e": { "type": "end", "text": "bye" } } }),
            USSD_SCREEN,
        )
        .unwrap();
        let (mut s, _) = flow.begin(USSD_SCREEN);
        for _ in 0..MAX_STEPS {
            assert!(!flow.step(&mut s, "1", USSD_SCREEN).end);
        }
        assert!(flow.step(&mut s, "1", USSD_SCREEN).end);
    }

    #[test]
    fn placeholders() {
        let mut answers = BTreeMap::new();
        answers.insert("name".to_string(), "Jane".to_string());
        assert_eq!(fill("Hi {{name}}, {{ missing }}!", &answers), "Hi Jane, !");
        assert_eq!(fill("broken {{name", &answers), "broken {{name");
        assert!(Condition::In {
            values: vec!["Yes".into(), "Y".into()]
        }
        .matches(" y "));
        assert!(Condition::Between { min: 1.0, max: 3.0 }.matches("3"));
        assert!(!Condition::Gt { value: 1.0 }.matches("abc"));
        assert!(Condition::Contains {
            value: "late".into()
        }
        .matches("Delivery was LATE"));
    }
}
