//! Finds apps and projects by their names.

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::apps::App;
use crate::place::Checkout;
use crate::projects::Project;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    App(App),
    Project(Checkout),
}

/// The apps and the projects that match, with the best match first.
pub fn search(query: &str, apps: &[App], projects: &[Project]) -> Vec<Found> {
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buffer = Vec::new();
    let mut score = |text: &str| pattern.score(Utf32Str::new(text, &mut buffer), &mut matcher);

    let mut found = Vec::new();
    for app in apps {
        let name = score(&app.name);
        // A match in the name is better than the same match in a keyword.
        let keyword = app.keywords.iter().filter_map(|text| score(text)).max();
        if let Some(score) = name.max(keyword.map(|score| score / 2)) {
            found.push((score, Found::App(app.clone())));
        }
    }
    for project in projects {
        for checkout in std::iter::once(&project.main).chain(&project.worktrees) {
            if let Some(score) = score(&format!("{} {}", checkout.repo, checkout.branch)) {
                found.push((score, Found::Project(checkout.clone())));
            }
        }
    }
    found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    found.into_iter().map(|(_, found)| found).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(query: &str) -> Vec<String> {
        let app = |name: &str, keywords: &[&str]| App {
            id: name.to_lowercase(),
            name: name.into(),
            keywords: keywords.iter().map(|text| (*text).into()).collect(),
            icon: None,
        };
        let checkout = |branch: &str| Checkout {
            path: "/code/golem".into(),
            repo: "golem".into(),
            branch: branch.into(),
        };
        let apps = [
            app("Files", &["browser", "folder"]),
            app("Browser", &[]),
            app("設定", &["Settings"]),
        ];
        let projects = [Project {
            main: checkout("main"),
            worktrees: vec![checkout("fix-auth")],
        }];
        search(query, &apps, &projects)
            .into_iter()
            .map(|found| match found {
                Found::App(app) => app.name,
                Found::Project(checkout) => checkout.branch,
            })
            .collect()
    }

    #[test]
    fn finds_apps_and_projects() {
        assert_eq!(names("browser"), ["Browser", "Files"]);
        assert_eq!(names("定"), ["設定"]);
        assert_eq!(names("golem"), ["main", "fix-auth"]);
        assert_eq!(names("golem auth"), ["fix-auth"]);
        assert!(names("xyz").is_empty());
    }
}
