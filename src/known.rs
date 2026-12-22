pub const REQUIRE_PATHS: &[(&str, &[&str])] = &[
    ("action_policy", &["action_policy"]),
    (
        "actionpack",
        &[
            "action_controller",
            "action_dispatch",
            "abstract_controller",
            "action_pack",
        ],
    ),
    ("actioncable", &["action_cable"]),
    ("actionmailbox", &["action_mailbox"]),
    ("actionmailer", &["action_mailer"]),
    ("actiontext", &["action_text"]),
    ("actionview", &["action_view"]),
    ("activejob", &["active_job"]),
    ("activemodel", &["active_model"]),
    ("activerecord", &["active_record", "arel"]),
    ("activestorage", &["active_storage"]),
    ("activesupport", &["active_support"]),
    (
        "active_model_serializers",
        &["active_model_serializers", "active_model/serializer"],
    ),
    (
        "activerecord-session_store",
        &["active_record/session_store"],
    ),
    ("argon2", &["argon2"]),
    ("attr_encrypted", &["attr_encrypted"]),
    ("aws-sdk-core", &["aws-sdk-core"]),
    ("aws-sdk-s3", &["aws-sdk-s3"]),
    ("aws-sdk-sqs", &["aws-sdk-sqs"]),
    (
        "azure-storage-blob",
        &["azure/storage/blob", "azure-storage-blob"],
    ),
    ("batch-loader", &["batch-loader", "batch_loader"]),
    ("bcrypt", &["bcrypt"]),
    ("better_errors", &["better_errors"]),
    ("binding_of_caller", &["binding_of_caller"]),
    ("bootsnap", &["bootsnap", "bootsnap/setup"]),
    ("brakeman", &["brakeman"]),
    ("bullet", &["bullet"]),
    ("bundler-audit", &["bundler/audit"]),
    ("byebug", &["byebug"]),
    ("concurrent-ruby", &["concurrent"]),
    ("capybara", &["capybara"]),
    ("cssbundling-rails", &["cssbundling-rails"]),
    ("dalli", &["dalli"]),
    ("database_cleaner", &["database_cleaner"]),
    (
        "database_cleaner-active_record",
        &[
            "database_cleaner/active_record",
            "database_cleaner-active_record",
        ],
    ),
    ("ddtrace", &["datadog", "ddtrace"]),
    ("delayed_job", &["delayed_job"]),
    ("devise", &["devise"]),
    ("doorkeeper", &["doorkeeper"]),
    ("elasticsearch", &["elasticsearch"]),
    ("factory_bot", &["factory_bot"]),
    ("factory_bot_rails", &["factory_bot_rails"]),
    ("faker", &["faker"]),
    ("falcon", &["falcon"]),
    ("faraday", &["faraday"]),
    ("faraday-retry", &["faraday/retry"]),
    ("fast_blank", &["fast_blank"]),
    ("goldiloader", &["goldiloader"]),
    ("good_job", &["good_job"]),
    ("google-cloud-pubsub", &["google/cloud/pubsub"]),
    ("google-cloud-storage", &["google/cloud/storage"]),
    ("google-protobuf", &["google/protobuf"]),
    ("graphql", &["graphql"]),
    ("graphql-batch", &["graphql/batch"]),
    ("grpc", &["grpc"]),
    ("hiredis", &["hiredis"]),
    ("http", &["http"]),
    ("httparty", &["httparty"]),
    (
        "image_processing",
        &[
            "image_processing",
            "image_processing/vips",
            "image_processing/mini_magick",
        ],
    ),
    ("importmap-rails", &["importmap-rails"]),
    ("jsbundling-rails", &["jsbundling-rails"]),
    ("jwt", &["jwt"]),
    ("kaminari", &["kaminari"]),
    ("listen", &["listen"]),
    ("mail", &["mail"]),
    ("memory_profiler", &["memory_profiler"]),
    ("mini_magick", &["mini_magick"]),
    ("mysql2", &["mysql2"]),
    ("newrelic_rpm", &["newrelic_rpm"]),
    ("nokogiri", &["nokogiri"]),
    ("nokogiri-diff", &["nokogiri/diff"]),
    ("omniauth", &["omniauth"]),
    (
        "omniauth-oauth2",
        &["omniauth-oauth2", "omniauth/strategies/oauth2"],
    ),
    ("opensearch-ruby", &["opensearch-ruby", "opensearch"]),
    ("pagy", &["pagy"]),
    ("pg", &["pg"]),
    ("premailer-rails", &["premailer/rails", "premailer-rails"]),
    ("pry", &["pry"]),
    ("pry-byebug", &["pry-byebug"]),
    ("pry-rails", &["pry-rails"]),
    ("puma", &["puma"]),
    ("railties", &["rails"]),
    ("pundit", &["pundit"]),
    ("rack-attack", &["rack/attack"]),
    ("rack-cors", &["rack/cors"]),
    (
        "rack-mini-profiler",
        &["rack-mini-profiler", "rack/mini_profiler"],
    ),
    ("ransack", &["ransack"]),
    ("redis", &["redis"]),
    ("redis-namespace", &["redis-namespace", "redis/namespace"]),
    ("redis-rails", &["redis-rails", "redis/rails"]),
    ("resque", &["resque"]),
    ("rest-client", &["rest-client", "rest_client"]),
    ("rspec-core", &["rspec/core"]),
    ("rspec-expectations", &["rspec/expectations"]),
    ("rspec-mocks", &["rspec/mocks"]),
    ("rspec-rails", &["rspec/rails", "rspec-rails"]),
    ("rubocop", &["rubocop"]),
    ("rubyzip", &["zip", "rubyzip"]),
    (
        "rubocop-performance",
        &["rubocop-performance", "rubocop/performance"],
    ),
    ("rubocop-rails", &["rubocop-rails", "rubocop/rails"]),
    ("rubocop-rspec", &["rubocop-rspec", "rubocop/rspec"]),
    ("ruby-kafka", &["kafka"]),
    ("ruby-openai", &["openai"]),
    ("ruby-progressbar", &["ruby-progressbar"]),
    ("ruby-saml", &["onelogin/ruby-saml"]),
    ("ruby-vips", &["vips", "ruby-vips"]),
    ("sass-rails", &["sass-rails", "sass/rails"]),
    ("sassc", &["sassc"]),
    ("sassc-embedded", &["sassc-embedded"]),
    ("sassc-rails", &["sassc-rails", "sassc/rails"]),
    ("scout_apm", &["scout_apm"]),
    ("searchkick", &["searchkick"]),
    (
        "selenium-webdriver",
        &["selenium-webdriver", "selenium/webdriver"],
    ),
    ("sidekiq", &["sidekiq"]),
    ("sidekiq-cron", &["sidekiq-cron", "sidekiq/cron"]),
    ("simplecov", &["simplecov"]),
    ("simplecov-lcov", &["simplecov-lcov", "simplecov/lcov"]),
    ("skylight", &["skylight"]),
    ("solid_cable", &["solid_cable"]),
    ("solid_cache", &["solid_cache"]),
    ("solid_queue", &["solid_queue", "puma/plugin/solid_queue"]),
    ("spring", &["spring"]),
    (
        "spring-watcher-listen",
        &["spring-watcher-listen", "spring/watcher/listen"],
    ),
    ("sqlite3", &["sqlite3"]),
    ("stackprof", &["stackprof"]),
    ("stimulus-rails", &["stimulus-rails"]),
    (
        "tailwindcss-rails",
        &["tailwindcss-rails", "puma/plugin/tailwindcss"],
    ),
    ("thin", &["thin"]),
    ("timecop", &["timecop"]),
    ("turbo-rails", &["turbo-rails"]),
    ("typhoeus", &["typhoeus"]),
    ("tzinfo-data", &["tzinfo/data"]),
    ("unicorn", &["unicorn"]),
    ("vcr", &["vcr"]),
    ("view_component", &["view_component"]),
    ("webdrivers", &["webdrivers"]),
    ("webmock", &["webmock"]),
    ("will_paginate", &["will_paginate"]),
    ("activerecord-import", &["activerecord-import"]),
    ("cancancan", &["cancancan", "cancan"]),
];

pub const MODULE_NAMES: &[(&str, &[&str])] = &[
    ("action_policy", &["ActionPolicy"]),
    (
        "actionpack",
        &[
            "ActionController",
            "ActionDispatch",
            "AbstractController",
            "ActionPack",
        ],
    ),
    ("actioncable", &["ActionCable"]),
    ("actionmailbox", &["ActionMailbox"]),
    ("actionmailer", &["ActionMailer"]),
    ("actiontext", &["ActionText"]),
    ("actionview", &["ActionView"]),
    ("activejob", &["ActiveJob"]),
    ("activemodel", &["ActiveModel"]),
    ("activerecord", &["ActiveRecord", "Arel"]),
    ("activestorage", &["ActiveStorage"]),
    ("activesupport", &["ActiveSupport"]),
    (
        "active_model_serializers",
        &["ActiveModel::Serializer", "ActiveModelSerializers"],
    ),
    ("activerecord-import", &["ActiveRecord::Import"]),
    (
        "activerecord-session_store",
        &["ActiveRecord::SessionStore"],
    ),
    ("argon2", &["Argon2"]),
    ("aws-sdk-cloudwatch", &["Aws::CloudWatch"]),
    ("aws-sdk-core", &["Aws"]),
    ("aws-sdk-dynamodb", &["Aws::DynamoDB"]),
    ("aws-sdk-s3", &["Aws::S3"]),
    ("aws-sdk-sqs", &["Aws::SQS"]),
    ("azure-storage-blob", &["Azure::Storage::Blob"]),
    ("batch-loader", &["BatchLoader"]),
    ("bcrypt", &["BCrypt"]),
    ("bootsnap", &["Bootsnap"]),
    ("bullet", &["Bullet"]),
    ("cancancan", &["CanCanCan", "CanCan"]),
    ("concurrent-ruby", &["Concurrent"]),
    ("dalli", &["Dalli"]),
    ("database_cleaner", &["DatabaseCleaner"]),
    (
        "database_cleaner-active_record",
        &["DatabaseCleaner::ActiveRecord"],
    ),
    ("database_cleaner-core", &["DatabaseCleaner"]),
    ("database_cleaner-redis", &["DatabaseCleaner::Redis"]),
    ("delayed_job", &["Delayed::Job", "DelayedJob"]),
    ("devise", &["Devise"]),
    ("doorkeeper", &["Doorkeeper"]),
    ("elasticsearch", &["Elasticsearch"]),
    ("factory_bot", &["FactoryBot"]),
    ("faraday-net_http", &["Faraday::NetHttp"]),
    ("faraday-retry", &["Faraday::Retry"]),
    ("fast_blank", &["FastBlank"]),
    ("ffi", &["FFI"]),
    ("goldiloader", &["Goldiloader"]),
    ("good_job", &["GoodJob"]),
    ("google-cloud-pubsub", &["Google::Cloud::PubSub"]),
    ("google-cloud-storage", &["Google::Cloud::Storage"]),
    ("google-protobuf", &["Google::Protobuf"]),
    ("graphql", &["GraphQL"]),
    ("graphql-batch", &["GraphQL::Batch"]),
    ("hiredis", &["Hiredis"]),
    ("http", &["HTTP"]),
    ("httparty", &["HTTParty"]),
    ("httpx", &["HTTPX"]),
    ("image_processing", &["ImageProcessing"]),
    ("importmap-rails", &["Importmap"]),
    ("json-schema", &["JSON::Schema", "JSON::Validator"]),
    ("jwt", &["JWT"]),
    ("kaminari", &["Kaminari"]),
    ("mail", &["Mail"]),
    ("mini_magick", &["MiniMagick"]),
    ("mini_portile2", &["MiniPortile"]),
    ("mutex_m", &["Mutex_m"]),
    ("mysql2", &["Mysql2"]),
    ("net-http-persistent", &["Net::HTTP::Persistent"]),
    ("nokogiri", &["Nokogiri"]),
    ("observer", &["Observable"]),
    ("omniauth", &["OmniAuth"]),
    ("omniauth-oauth2", &["OmniAuth::Strategies::OAuth2"]),
    ("opentelemetry-api", &["OpenTelemetry"]),
    ("ostruct", &["OpenStruct"]),
    ("pagy", &["Pagy"]),
    ("parallel", &["Parallel"]),
    ("parallel_tests", &["ParallelTests"]),
    ("pg", &["PG"]),
    ("pry-byebug", &["PryByebug"]),
    ("pundit", &["Pundit"]),
    ("rack-attack", &["Rack::Attack"]),
    ("rack-cors", &["Rack::Cors"]),
    ("rack-mini-profiler", &["Rack::MiniProfiler"]),
    ("rack-protection", &["Rack::Protection"]),
    ("rack-proxy", &["Rack::Proxy"]),
    ("railties", &["Rails"]),
    ("ransack", &["Ransack"]),
    ("redis", &["Redis"]),
    ("resque", &["Resque"]),
    ("rest-client", &["RestClient"]),
    ("rspec-core", &["RSpec", "RSpec::Core"]),
    ("rspec-expectations", &["RSpec::Expectations"]),
    ("rspec-mocks", &["RSpec::Mocks"]),
    ("rspec-rails", &["RSpec::Rails"]),
    ("rubocop-ast", &["RuboCop::AST"]),
    ("rubocop-performance", &["RuboCop::Performance"]),
    ("rubocop-rails", &["RuboCop::Rails"]),
    ("rubocop-rspec", &["RuboCop::RSpec"]),
    ("ruby-vips", &["Vips"]),
    ("rubyzip", &["Zip"]),
    ("sass-rails", &["Sass::Rails"]),
    ("sassc", &["SassC"]),
    ("sassc-embedded", &["SassC"]),
    ("sassc-rails", &["SassC::Rails"]),
    ("searchkick", &["Searchkick"]),
    ("sentry-ruby", &["Sentry"]),
    ("shoulda-context", &["Shoulda::Context"]),
    ("shoulda-matchers", &["Shoulda::Matchers"]),
    ("sidekiq", &["Sidekiq"]),
    ("sidekiq-cron", &["Sidekiq::Cron"]),
    ("solid_cable", &["SolidCable"]),
    ("solid_cache", &["SolidCache"]),
    ("solid_queue", &["SolidQueue"]),
    ("sqlite3", &["SQLite3"]),
    ("stimulus-rails", &["Stimulus"]),
    ("tilt", &["Tilt"]),
    ("trilogy", &["Trilogy"]),
    ("turbo-rails", &["Turbo"]),
    ("tzinfo", &["TZInfo"]),
    ("tzinfo-data", &["TZInfo::Data"]),
    ("view_component", &["ViewComponent"]),
    ("will_paginate", &["WillPaginate"]),
];

pub fn require_paths_for(gem_name: &str) -> Option<&'static [&'static str]> {
    REQUIRE_PATHS
        .iter()
        .find_map(|(name, values)| (*name == gem_name).then_some(*values))
}

pub fn module_names_for(gem_name: &str) -> Option<&'static [&'static str]> {
    MODULE_NAMES
        .iter()
        .find_map(|(name, values)| (*name == gem_name).then_some(*values))
}

/// Gems that Ruby ships. Code can use their constants without any gem in the
/// Gemfile, so they never prove that a gem depending on them is needed.
const STDLIB_GEMS: &[&str] = &[
    "abbrev",
    "base64",
    "benchmark",
    "bigdecimal",
    "bundler",
    "cgi",
    "cmath",
    "csv",
    "date",
    "dbm",
    "delegate",
    "did_you_mean",
    "digest",
    "drb",
    "e2mmap",
    "english",
    "erb",
    "error_highlight",
    "etc",
    "fcntl",
    "fiddle",
    "fileutils",
    "find",
    "forwardable",
    "getoptlong",
    "io-console",
    "io-nonblock",
    "io-wait",
    "ipaddr",
    "irb",
    "json",
    "logger",
    "matrix",
    "monitor",
    "mutex_m",
    "net-ftp",
    "net-http",
    "net-imap",
    "net-pop",
    "net-protocol",
    "net-smtp",
    "nkf",
    "observer",
    "open-uri",
    "open3",
    "openssl",
    "optparse",
    "ostruct",
    "pathname",
    "pp",
    "prettyprint",
    "prime",
    "prism",
    "pstore",
    "psych",
    "racc",
    "rake",
    "rdoc",
    "readline",
    "reline",
    "resolv",
    "resolv-replace",
    "rexml",
    "rinda",
    "ripper",
    "rss",
    "ruby2_keywords",
    "scanf",
    "sdbm",
    "securerandom",
    "set",
    "shell",
    "shellwords",
    "singleton",
    "stringio",
    "strscan",
    "sync",
    "syntax_suggest",
    "syslog",
    "tempfile",
    "thread",
    "thwait",
    "time",
    "timeout",
    "tmpdir",
    "tracer",
    "tsort",
    "un",
    "uri",
    "weakref",
    "webrick",
    "yaml",
    "zlib",
];

pub fn is_stdlib_gem(gem_name: &str) -> bool {
    STDLIB_GEMS.binary_search(&gem_name).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn require_path_table_has_unique_nonempty_entries() {
        assert_valid_table(REQUIRE_PATHS);
        assert_unique_keys(REQUIRE_PATHS);
        for (gem, paths) in REQUIRE_PATHS {
            for path in *paths {
                assert!(
                    !path.chars().any(char::is_whitespace),
                    "require path for {gem} contains whitespace: {path}"
                );
            }
        }
    }

    #[test]
    fn module_name_table_has_unique_nonempty_entries() {
        assert_valid_table(MODULE_NAMES);
        assert_unique_keys(MODULE_NAMES);
        for (gem, names) in MODULE_NAMES {
            for name in *names {
                for segment in name.split("::") {
                    let first = segment
                        .chars()
                        .next()
                        .unwrap_or_else(|| panic!("empty module segment for {gem}: {name}"));
                    assert!(
                        first.is_ascii_uppercase(),
                        "module name for {gem} has invalid segment: {name}"
                    );
                }
            }
        }
    }

    #[test]
    fn stdlib_gems_are_sorted_for_binary_search() {
        assert!(STDLIB_GEMS.is_sorted());
        assert!(is_stdlib_gem("json") && !is_stdlib_gem("minitest"));
    }

    fn assert_valid_table(table: &[(&str, &[&str])]) {
        assert!(!table.is_empty());
        for (key, values) in table {
            assert!(!key.is_empty(), "empty known gem key");
            assert!(!values.is_empty(), "empty mapping for {key}");
            for value in *values {
                assert!(!value.is_empty(), "empty mapping value for {key}");
            }
        }
    }

    fn assert_unique_keys(table: &[(&str, &[&str])]) {
        let mut keys = HashSet::new();
        for (key, _) in table {
            assert!(keys.insert(*key), "duplicate known gem key: {key}");
        }
    }
}
