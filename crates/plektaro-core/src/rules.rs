// SPDX-License-Identifier: MIT
//! Rule sets (RFC 0001, 8): what a work requires – who changes the rules and adds persons, protected refs, reviews,
//! environments. People write them as `.plektaro/rules.toml`; the `rules` event holds the same as JSON.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Who must agree: `threshold` distinct persons of `group`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quorum {
    /// A group of the rule set.
    pub group: String,
    /// How many distinct persons; at least 1.
    #[serde(default = "one")]
    pub threshold: u32,
}

/// Reviews a merge needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reviews {
    /// A group of the rule set.
    pub group: String,
    /// How many distinct persons approve.
    #[serde(default = "one")]
    pub threshold: u32,
    /// Whether the proposal's author counts.
    #[serde(default)]
    pub author_counts: bool,
    /// Whether approvals of an earlier head count when the later head only merges the target. OPEN: not checked yet
    /// – a verifier treats it as `false`.
    #[serde(default)]
    pub carry: bool,
}

/// The shape of a ref's history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum History {
    /// Merge commits too.
    #[default]
    Any,
    /// New commits have one parent only.
    Linear,
}

/// A protected ref or set of refs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Protect {
    /// A glob over ref names.
    pub refs: String,
    /// Who may move it directly; absent, only merges of proposals move it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<Quorum>,
    /// What a merge of a proposal into it needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<Reviews>,
    /// The checks – jobs of a CI, by name – that must have ended well on the commit that is brought: a merged
    /// proposal's head, or where the ref is moved to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
    /// Its history's shape. OPEN: checked by a verifier with the Git objects – not yet.
    #[serde(default)]
    pub history: History,
    /// Whether moves that are not fast-forwards are allowed. OPEN: as `history`.
    #[serde(default)]
    pub force: bool,
    /// Whether it may be deleted.
    #[serde(default)]
    pub delete: bool,
}

/// Files whose change needs further reviews.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paths {
    /// A glob over paths in the work.
    #[serde(rename = "match")]
    pub pattern: String,
    /// The reviews they need as well. OPEN: checked by a verifier with the Git objects – not yet.
    pub reviews: Reviews,
}

/// Approvals a deployment needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approvals {
    /// A group of the rule set.
    pub group: String,
    /// How many distinct persons approve.
    #[serde(default = "one")]
    pub threshold: u32,
    /// Whether the person behind the run counts.
    #[serde(default)]
    pub requester_counts: bool,
}

/// Where a work is deployed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    /// Its name, e.g. `production`.
    pub name: String,
    /// A glob over ref names: only commits a valid `ref_update` put on a matching ref go there.
    pub commits: String,
    /// Who approves.
    pub approvals: Approvals,
    /// An approval older than this when the job asks does not count – an ISO 8601 duration such as `PT1H`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_for: Option<String>,
}

/// A rule set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleSet {
    /// Who agrees to a new rule set.
    pub rules: Quorum,
    /// Who adds persons and their first keys. OPEN: a threshold above 1 – one person of the group counts for now.
    pub members: Quorum,
    /// The groups: names and handles.
    #[serde(default)]
    pub groups: BTreeMap<String, Vec<String>>,
    /// Protected refs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protect: Vec<Protect>,
    /// Files that need further reviews.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<Paths>,
    /// Environments.
    #[serde(default, rename = "environment", skip_serializing_if = "Vec::is_empty")]
    pub environments: Vec<Environment>,
}

fn one() -> u32 {
    1
}

impl RuleSet {
    /// Whether `handle` is in `group`.
    pub fn in_group(&self, group: &str, handle: &str) -> bool {
        self.groups.get(group).is_some_and(|handles| handles.iter().any(|h| h == handle))
    }

    /// The first protection whose glob matches the ref, if any.
    pub fn protection(&self, reference: &str) -> Option<&Protect> {
        self.protect.iter().find(|p| glob(&p.refs, reference))
    }

    /// The environment of this name.
    pub fn environment(&self, name: &str) -> Option<&Environment> {
        self.environments.iter().find(|e| e.name == name)
    }
}

/// Whether a glob matches a name of `/`-separated segments: `*` stands for any part of one segment, `**` for any
/// number of whole segments.
pub fn glob(pattern: &str, name: &str) -> bool {
    fn segments(pattern: &[&str], name: &[&str]) -> bool {
        match pattern.split_first() {
            None => name.is_empty(),
            Some((&"**", rest)) => (0..=name.len()).any(|skip| segments(rest, &name[skip..])),
            Some((first, rest)) => {
                name.split_first().is_some_and(|(segment, others)| one(first, segment) && segments(rest, others))
            }
        }
    }
    fn one(pattern: &str, text: &str) -> bool {
        match pattern.split_once('*') {
            None => pattern == text,
            Some((head, tail)) => {
                text.strip_prefix(head).is_some_and(|text| (0..=text.len()).any(|at| one(tail, &text[at..])))
            }
        }
    }
    let pattern: Vec<&str> = pattern.split('/').collect();
    let name: Vec<&str> = name.split('/').collect();
    segments(&pattern, &name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_segments() {
        assert!(glob("refs/heads/main", "refs/heads/main"));
        assert!(!glob("refs/heads/main", "refs/heads/mainline"));
        assert!(glob("refs/tags/v*", "refs/tags/v1.2.0"));
        assert!(!glob("refs/tags/v*", "refs/tags/x1"));
        assert!(!glob("refs/tags/*", "refs/tags/a/b"));
        assert!(glob("deploy/**", "deploy/a/b/c.yml"));
        assert!(glob("refs/**/main", "refs/main"));
        assert!(glob("refs/**/main", "refs/heads/x/main"));
        assert!(glob("*.md", "README.md") && !glob("*.md", "docs/README.md"));
        assert!(glob("a*b*c", "aXbYc") && !glob("a*b*c", "aXcYb"));
    }

    #[test]
    fn a_rule_set_reads_as_the_rfc_writes_it() {
        let json = r#"{
            "rules": {"group": "maintainers", "threshold": 2},
            "members": {"group": "maintainers"},
            "groups": {"maintainers": ["ada", "lin"], "ops": ["kim", "lin"]},
            "protect": [{"refs": "refs/heads/main", "push": {"group": "maintainers"}, "history": "linear",
                         "reviews": {"group": "maintainers", "threshold": 1}}],
            "paths": [{"match": "deploy/**", "reviews": {"group": "ops"}}],
            "environment": [{"name": "production", "commits": "refs/tags/v*",
                             "approvals": {"group": "ops", "threshold": 1}, "valid_for": "PT1H"}]
        }"#;
        let set: RuleSet = serde_json::from_str(json).unwrap();
        assert_eq!(set.rules.threshold, 2);
        assert_eq!(set.members.threshold, 1);
        assert!(set.in_group("ops", "kim") && !set.in_group("ops", "ada") && !set.in_group("nobody", "ada"));
        assert_eq!(set.protection("refs/heads/main").unwrap().history, History::Linear);
        assert!(set.protection("refs/heads/topic").is_none());
        assert_eq!(set.environment("production").unwrap().valid_for.as_deref(), Some("PT1H"));
        assert_eq!(set.paths[0].pattern, "deploy/**");
        let again: RuleSet = serde_json::from_value(serde_json::to_value(&set).unwrap()).unwrap();
        assert_eq!(again, set);
    }
}
