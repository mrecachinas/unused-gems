//! Usage of gems that the Gemfile doesn't declare.
//!
//! With only sentry-rails in the Gemfile, `Sentry.init` refers to sentry-ruby,
//! which is in the bundle because sentry-rails depends on it. That proves
//! sentry-rails is needed. `ActionController::Base` says nothing about
//! responders, though: actionpack is there because of rails anyway.

use std::collections::{HashMap, HashSet};

use crate::introspect::{own_module_forms, NamespaceClaims};

/// How undeclared gems get into the bundle.
pub struct Providers<'a> {
    declared: HashSet<&'a str>,
    dependencies: &'a HashMap<String, Vec<String>>,
    /// Undeclared gem → the needed gem that brings it in, or `None` if several do.
    sources: HashMap<&'a str, Option<&'a str>>,
}

impl<'a> Providers<'a> {
    /// `needed` are the declared gems that have evidence of their own.
    pub fn new(
        declared: impl IntoIterator<Item = &'a str>,
        needed: impl IntoIterator<Item = &'a str>,
        dependencies: &'a HashMap<String, Vec<String>>,
    ) -> Self {
        let declared: HashSet<&str> = declared.into_iter().collect();
        let mut sources: HashMap<&str, Option<&str>> = HashMap::new();
        for gem in needed {
            let mut visited = HashSet::new();
            let mut pending = vec![gem];
            while let Some(current) = pending.pop() {
                for dependency in dependencies.get(current).into_iter().flatten() {
                    let dependency = dependency.as_str();
                    if declared.contains(dependency) || !visited.insert(dependency) {
                        continue;
                    }
                    sources
                        .entry(dependency)
                        .and_modify(|source| *source = None)
                        .or_insert(Some(gem));
                    pending.push(dependency);
                }
            }
        }
        Providers {
            declared,
            dependencies,
            sources,
        }
    }

    /// Whether `name` would still be in the bundle without `gem`.
    fn is_provided_without(&self, name: &str, gem: &str) -> bool {
        self.declared.contains(name)
            || self
                .sources
                .get(name)
                .is_some_and(|source| *source != Some(gem))
    }

    /// Direct dependencies that are only available because of `gem`. Another
    /// gem may define the same constants, as rspec-core does for rspec, so
    /// those must not be available otherwise either.
    pub fn only_through(&self, gem: &str, claims: &NamespaceClaims) -> Vec<&'a str> {
        let dependencies = self.dependencies.get(gem).into_iter().flatten();
        dependencies
            .map(String::as_str)
            .filter(|dependency| {
                !crate::known::is_stdlib_gem(dependency)
                    && !self.is_provided_without(dependency, gem)
                    && !own_module_forms(dependency)
                        .iter()
                        .flat_map(|name| claims.module_owners(name))
                        .any(|owner| owner != dependency && self.is_provided_without(owner, gem))
            })
            .collect()
    }
}

/// Whether two gems belong to the same family by name, such as sentry-ruby and
/// sentry-rails. Only then does a constant of the dependency count: the names
/// of unrelated ones are too generic (`Parser` for rubocop's parser gem) and
/// more likely refer to the app's own code.
pub fn is_related(gem: &str, dependency: &str) -> bool {
    const GENERIC: &[&str] = &["core", "gem", "rails", "ruby"];
    let words = |name: &'_ str| -> HashSet<String> {
        let words = name.split(['-', '_', '.']);
        words
            .filter(|word| word.len() >= 3 && !GENERIC.contains(word))
            .map(str::to_ascii_lowercase)
            .collect()
    };
    !words(gem).is_disjoint(&words(dependency))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only_through(
        gem: &str,
        declared: &[&str],
        needed: &[&str],
        dependencies: &[(&str, &[&str])],
    ) -> Vec<String> {
        let dependencies: HashMap<String, Vec<String>> = dependencies
            .iter()
            .map(|(gem, deps)| {
                let deps = deps.iter().map(|dep| dep.to_string()).collect();
                (gem.to_string(), deps)
            })
            .collect();
        let names: Vec<String> = declared.iter().map(|name| name.to_string()).collect();
        let claims = NamespaceClaims::build(&names, dependencies.keys());
        let providers = Providers::new(
            declared.iter().copied(),
            needed.iter().copied(),
            &dependencies,
        );
        let found = providers.only_through(gem, &claims);
        found.into_iter().map(str::to_string).collect()
    }

    #[test]
    fn dependency_of_one_gem_proves_it_is_needed() {
        let dependencies: &[(&str, &[&str])] = &[
            ("sentry-rails", &["railties", "sentry-ruby", "json"]),
            ("sentry-sidekiq", &["sentry-ruby", "sidekiq"]),
            ("rails", &["railties"]),
            ("sentry-ruby", &[]),
        ];
        let sentry = ["sentry-ruby"];
        let one: &[&str] = &["rails", "sentry-rails"];
        assert_eq!(
            only_through("sentry-rails", one, &["rails"], dependencies),
            sentry
        );
        // Neither has evidence of its own, but `Sentry.init` needs one of them.
        let both: &[&str] = &["rails", "sentry-rails", "sentry-sidekiq"];
        for gem in ["sentry-rails", "sentry-sidekiq"] {
            let needed: &[&str] = &["rails"];
            let expected: &[&str] = if gem == "sentry-rails" {
                &["sentry-ruby"]
            } else {
                &["sentry-ruby", "sidekiq"]
            };
            assert_eq!(only_through(gem, both, needed, dependencies), expected);
        }
        assert!(only_through(
            "sentry-rails",
            both,
            &["rails", "sentry-sidekiq"],
            dependencies
        )
        .is_empty());
    }

    #[test]
    fn related_gems_share_a_distinctive_word() {
        for (gem, dependency) in [
            ("sentry-rails", "sentry-ruby"),
            ("vite_rails", "vite_ruby"),
            ("pry-byebug", "byebug"),
        ] {
            assert!(is_related(gem, dependency), "{gem} {dependency}");
        }
        for (gem, dependency) in [
            ("rubocop", "parser"),
            ("sassc-rails", "sprockets-rails"),
            ("active_record_union", "activerecord"),
        ] {
            assert!(!is_related(gem, dependency), "{gem} {dependency}");
        }
    }

    #[test]
    fn dependency_available_otherwise_proves_nothing() {
        let dependencies: &[(&str, &[&str])] = &[
            ("responders", &["actionpack", "railties"]),
            ("rails", &["actionpack", "railties"]),
            ("guard-rspec", &["guard", "rspec"]),
            ("rspec", &["rspec-core"]),
            ("rspec-rails", &["rspec-core"]),
            ("rspec-core", &[]),
            ("factory_bot_rails", &["factory_bot"]),
        ];
        let none: [&str; 0] = [];
        assert_eq!(
            only_through(
                "responders",
                &["rails", "responders"],
                &["rails"],
                dependencies
            ),
            none
        );
        // `RSpec` comes from rspec-core, which rspec-rails brings in.
        assert_eq!(
            only_through(
                "guard-rspec",
                &["guard-rspec", "rspec-rails"],
                &["rspec-rails"],
                dependencies
            ),
            ["guard"]
        );
        assert_eq!(
            only_through(
                "factory_bot_rails",
                &["factory_bot", "factory_bot_rails"],
                &[],
                dependencies
            ),
            none
        );
    }
}
