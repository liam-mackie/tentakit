//! Holds every tool and answers the two questions the UI/CLI ask: "give me a
//! tool by id" and "which tools match this query".

use crate::tool::Tool;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

pub struct Registry {
    tools: Vec<Box<dyn Tool>>,
}

impl Registry {
    pub fn with_builtins() -> Self {
        Self { tools: crate::tools::builtins() }
    }

    pub fn all(&self) -> &[Box<dyn Tool>] {
        &self.tools
    }

    pub fn get(&self, id: &str) -> Option<&dyn Tool> {
        self.tools.iter().find(|t| t.id() == id).map(Box::as_ref)
    }

    /// The `(id, name, description)` catalogue offered to the AI classifier. Tools
    /// that opt out of AI (`ai_excluded`, e.g. `shell.run`) and tools that exist
    /// only for the agentic loop (`agent_only`, e.g. `web.*`) are left out, so the
    /// router can only ever route to a safe, side-effect-free transform.
    pub fn classifier_candidates(&self) -> Vec<(&'static str, &'static str, &'static str)> {
        self.tools
            .iter()
            .filter(|t| !t.ai_excluded() && !t.agent_only())
            .map(|t| (t.id(), t.name(), t.description()))
            .collect()
    }

    /// Fuzzy search over name, id, and keywords. Empty query returns everything
    /// in registration order; otherwise results are sorted by score desc, name asc.
    pub fn search(&self, query: &str) -> Vec<&dyn Tool> {
        let q = query.trim();
        if q.is_empty() {
            return self.tools.iter().map(Box::as_ref).collect();
        }
        let pattern = Pattern::parse(q, CaseMatching::Smart, Normalization::Smart);
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut buf = Vec::new();
        let mut scored: Vec<(u32, &dyn Tool)> = self
            .tools
            .iter()
            .filter_map(|t| {
                let hay = haystack(t.as_ref());
                let score = pattern.score(Utf32Str::new(&hay, &mut buf), &mut matcher)?;
                Some((score, t.as_ref()))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name().cmp(b.1.name())));
        scored.into_iter().map(|(_, t)| t).collect()
    }
}

fn haystack(tool: &dyn Tool) -> String {
    let mut hay = format!("{} {}", tool.name(), tool.id());
    for kw in tool.keywords() {
        hay.push(' ');
        hay.push_str(kw);
    }
    hay
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(query: &str) -> Vec<&'static str> {
        Registry::with_builtins().search(query).into_iter().map(|t| t.id()).collect()
    }

    #[test]
    fn empty_query_returns_all_in_order() {
        let reg = Registry::with_builtins();
        let all: Vec<_> = reg.all().iter().map(|t| t.id()).collect();
        let searched: Vec<_> = reg.search("   ").into_iter().map(|t| t.id()).collect();
        assert_eq!(all, searched);
    }

    #[test]
    fn jwt_finds_decoder_first() {
        assert_eq!(ids("jwt").first(), Some(&"jwt.decode"));
    }

    #[test]
    fn b64_matches_base64_via_keyword() {
        assert_eq!(ids("b64").first(), Some(&"base64"));
    }

    #[test]
    fn case_finds_case_converter() {
        assert_eq!(ids("case").first(), Some(&"case.convert"));
    }

    #[test]
    fn fuzzy_subsequence_matches() {
        // "jsonfmt" is a subsequence of "json format".
        assert!(ids("jsonfmt").contains(&"json.format"));
    }

    #[test]
    fn unrelated_query_matches_nothing() {
        assert!(ids("zzzzz").is_empty());
    }

    #[test]
    fn classifier_candidates_exclude_shell_run() {
        let reg = Registry::with_builtins();
        // shell.run has side effects, so the AI classifier must never see it as a
        // candidate — even though it is a real, searchable tool.
        assert!(reg.get("shell.run").is_some(), "shell.run should still be a registered tool");
        let candidates = reg.classifier_candidates();
        assert!(
            !candidates.iter().any(|(id, _, _)| *id == "shell.run"),
            "shell.run must not be an AI classifier candidate"
        );
        // The safe transforms are still offered.
        assert!(candidates.iter().any(|(id, _, _)| *id == "jwt.decode"));
    }
}
