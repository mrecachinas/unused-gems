//! Settings in Rails configuration files that load gems by symbol or name,
//! without a require or constant (`config.cache_store = :mem_cache_store`).

use std::path::Path;

use ruby_prism::{Node, Visit};

use crate::types::RailsFact;

/// Whether a file is `config/application.rb`, an environment or an initializer.
/// They count at any depth, like requires do: monorepos hold several apps and
/// engines have a dummy one (`spec/dummy/config/…`).
pub(crate) fn is_rails_config(path: &Path) -> bool {
    let names = path.ancestors().filter_map(Path::file_name);
    names.clone().zip(names.skip(1)).any(|(name, parent)| {
        parent == "config"
            && ["application.rb", "environments", "initializers"]
                .iter()
                .any(|config| name == *config)
    })
}

pub(crate) fn settings(source: &[u8]) -> Vec<RailsFact> {
    if memchr::memmem::find(source, b"config").is_none() {
        return Vec::new();
    }
    let parsed = ruby_prism::parse(source);
    let mut visitor = SettingsVisitor { facts: Vec::new() };
    visitor.visit(&parsed.node());
    visitor.facts.sort();
    visitor.facts.dedup();
    visitor.facts
}

struct SettingsVisitor {
    facts: Vec<RailsFact>,
}

impl Visit<'_> for SettingsVisitor {
    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'_>) {
        if let Some(path) = setting_path(node, 2) {
            // A gem's railtie adds its own namespace: `config.lograge.enabled`.
            if let [namespace, _] = &path[..] {
                self.facts.push(RailsFact::Namespace(namespace.clone()));
            }
            let value = node
                .arguments()
                .filter(|_| node.is_attribute_write())
                .and_then(|arguments| arguments.arguments().iter().next());
            if let Some(value) = value {
                self.record(&path, &value);
            }
        }
        ruby_prism::visit_call_node(self, node);
    }
}

impl SettingsVisitor {
    fn record(&mut self, path: &[String], value: &Node<'_>) {
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        let fact: fn(String) -> RailsFact = match path[..] {
            ["active_storage", "service"] => RailsFact::StorageService,
            ["cache_store"] | ["action_controller", "cache_store"] => RailsFact::CacheStore,
            ["action_mailer", "delivery_method"] => RailsFact::DeliveryMethod,
            ["active_job", "queue_adapter"] => RailsFact::QueueAdapter,
            _ => return,
        };
        let mut values = Vec::new();
        possible_values(value, &mut values);
        for value in values {
            match value {
                Some(value) => self.facts.push(fact(value)),
                None if path[..] == ["active_storage", "service"] => {
                    self.facts.push(RailsFact::DynamicStorageService)
                }
                None => {}
            }
        }
    }
}

/// `["active_storage", "service"]` for `config.active_storage.service = …`, also
/// through `Rails.application.config` or `Rails.configuration`. A local
/// variable named `config` (`Devise.setup do |config|`) isn't Rails' own.
/// `ActionMailer::Base.delivery_method = …` is the same as `config.action_mailer`.
/// Paths longer than `max_len` give `None`; every shorter part is a call of its own.
fn setting_path(node: &ruby_prism::CallNode<'_>, max_len: usize) -> Option<Vec<String>> {
    let name = String::from_utf8_lossy(node.name().as_slice()).into_owned();
    let receiver = node.receiver();
    let is_root = match (name.as_str(), &receiver) {
        ("config", None) => true,
        ("config", Some(receiver)) => receiver
            .as_call_node()
            .is_some_and(|call| call.name().as_slice() == b"application" && on_rails(&call)),
        ("configuration", Some(_)) => on_rails(node),
        _ => false,
    };
    if is_root {
        return Some(Vec::new());
    }
    let receiver = receiver?;
    let mut path = if let Some(call) = receiver.as_call_node() {
        setting_path(&call, max_len.checked_sub(1)?)?
    } else {
        let constant = receiver.as_constant_path_node()?.location();
        match constant.as_slice() {
            b"ActionMailer::Base" => vec!["action_mailer".to_string()],
            b"ActiveJob::Base" => vec!["active_job".to_string()],
            _ => return None,
        }
    };
    path.push(match name.strip_suffix('=') {
        Some(attribute) if node.is_attribute_write() => attribute.to_string(),
        _ => name,
    });
    Some(path)
}

fn on_rails(call: &ruby_prism::CallNode<'_>) -> bool {
    call.receiver()
        .and_then(|receiver| receiver.as_constant_read_node())
        .is_some_and(|constant| constant.name().as_slice() == b"Rails")
}

/// The literals an expression can evaluate to, with `None` for a value only
/// known at run time: `ENV["S3"] ? :amazon : :local` gives both services, and
/// `ENV.fetch("SERVICE", "local").to_sym` gives `None` and the default.
fn possible_values(node: &Node<'_>, values: &mut Vec<Option<String>>) {
    let last = |statements: Option<ruby_prism::StatementsNode<'_>>,
                values: &mut Vec<Option<String>>| {
        if let Some(node) = statements.and_then(|body| body.body().iter().last()) {
            possible_values(&node, values);
        }
    };
    if let Some(symbol) = node.as_symbol_node() {
        values.push(Some(String::from_utf8_lossy(symbol.unescaped()).into()));
    } else if let Some(string) = node.as_string_node() {
        values.push(Some(String::from_utf8_lossy(string.unescaped()).into()));
    } else if let Some(array) = node.as_array_node() {
        // `config.cache_store = :redis_cache_store, { url: … }`
        if let Some(first) = array.elements().iter().next() {
            possible_values(&first, values);
        }
    } else if let Some(parentheses) = node.as_parentheses_node() {
        if let Some(body) = parentheses.body() {
            possible_values(&body, values);
        }
    } else if let Some(statements) = node.as_statements_node() {
        last(Some(statements), values);
    } else if let Some(branch) = node.as_if_node() {
        last(branch.statements(), values);
        if let Some(subsequent) = branch.subsequent() {
            possible_values(&subsequent, values);
        }
    } else if let Some(branch) = node.as_unless_node() {
        last(branch.statements(), values);
        last(branch.else_clause().and_then(|e| e.statements()), values);
    } else if let Some(branch) = node.as_else_node() {
        last(branch.statements(), values);
    } else if let Some(case) = node.as_case_node() {
        for condition in case.conditions().iter() {
            last(
                condition.as_when_node().and_then(|w| w.statements()),
                values,
            );
        }
        last(case.else_clause().and_then(|e| e.statements()), values);
    } else if let Some(either) = node.as_or_node() {
        possible_values(&either.left(), values);
        possible_values(&either.right(), values);
    } else if let Some(call) = node.as_call_node() {
        const CONVERSIONS: &[&[u8]] = &[b"to_sym", b"to_s", b"presence", b"freeze"];
        match call.receiver() {
            Some(receiver) if CONVERSIONS.contains(&call.name().as_slice()) => {
                possible_values(&receiver, values)
            }
            _ => {
                values.push(None);
                // `ENV.fetch("SERVICE", "local")`
                if call.name().as_slice() == b"fetch" {
                    let default = call.arguments().and_then(|a| a.arguments().iter().nth(1));
                    if let Some(default) = default {
                        possible_values(&default, values);
                    }
                }
            }
        }
    } else {
        values.push(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use RailsFact::*;

    #[test]
    fn literal_and_runtime_storage_services() {
        let storage = |name: &str| StorageService(name.into());
        for (value, expected) in [
            (":amazon", vec![storage("amazon")]),
            ("'amazon' # :other", vec![storage("amazon")]),
            (
                "ENV['S3'].present? ? :amazon : :local",
                vec![storage("amazon"), storage("local")],
            ),
            (
                "if a then :x elsif b then :y else :z end",
                vec![storage("x"), storage("y"), storage("z")],
            ),
            (
                "case a when 1 then :x else :y end",
                vec![storage("x"), storage("y")],
            ),
            (
                "ENV.fetch('SERVICE', 'local').to_sym",
                vec![storage("local"), DynamicStorageService],
            ),
            (
                "(ENV['SERVICE'] || :amazon).to_sym",
                vec![storage("amazon"), DynamicStorageService],
            ),
            ("\"dynamic_#{region}\"", vec![DynamicStorageService]),
        ] {
            let mut expected = expected;
            expected.push(Namespace("active_storage".into()));
            expected.sort();
            for receiver in ["config", "Rails.application.config", "Rails.configuration"] {
                let source = format!("{receiver}.active_storage.service = {value}\n");
                assert_eq!(settings(source.as_bytes()), expected, "{source}");
            }
        }
    }

    #[test]
    fn named_adapters_and_gem_namespaces() {
        let source = br#"Rails.application.configure do
  config.cache_store = :redis_cache_store, { url: ENV["REDIS_URL"] }
  config.action_controller.cache_store = [:mem_cache_store, "host"]
  config.action_mailer.delivery_method = ENV["REMOTE"] ? :letter_opener_web : :letter_opener
  config.active_job.queue_adapter = :good_job unless Rails.env.test?
  config.lograge.custom_payload { |controller| {} }
end
ActionMailer::Base.delivery_method = :ses_v2
"#;
        assert_eq!(
            settings(source),
            [
                CacheStore("mem_cache_store".into()),
                CacheStore("redis_cache_store".into()),
                DeliveryMethod("letter_opener".into()),
                DeliveryMethod("letter_opener_web".into()),
                DeliveryMethod("ses_v2".into()),
                QueueAdapter("good_job".into()),
                Namespace("action_controller".into()),
                Namespace("action_mailer".into()),
                Namespace("active_job".into()),
                Namespace("lograge".into()),
            ]
        );
    }

    #[test]
    fn only_rails_own_configuration_counts() {
        let source = br##"# config.lograge.enabled = true
Devise.setup do |config|
  config.redis.url = 1
  config.active_storage.service = :other
end
other.config.active_storage.service = :other
other_config.active_storage.service = :other
config.active_storage.service_name = :other
config.active_storage.service == :other
config.redis = {}
text = "config.cache_store = :mem_cache_store"
text = <<~DOC
  config.cache_store = :mem_cache_store
DOC
config . active_storage . service = # :other
  :after_comment
text = "#{config.active_storage.service = :interpolated}"
"##;
        assert_eq!(
            settings(source),
            [
                StorageService("after_comment".into()),
                StorageService("interpolated".into()),
                Namespace("active_storage".into()),
            ]
        );
    }

    #[test]
    fn rails_config_paths() {
        for path in [
            "config/application.rb",
            "config/environments/production.rb",
            "config/initializers/mail/smtp.rb",
            "apps/api/config/application.rb",
            "spec/dummy/config/environments/test.rb",
        ] {
            assert!(is_rails_config(Path::new(path)), "{path}");
        }
        for path in [
            "application.rb",
            "config/puma.rb",
            "config/lib/application.rb",
            "app/environments/config/puma.rb",
        ] {
            assert!(!is_rails_config(Path::new(path)), "{path}");
        }
    }
}
