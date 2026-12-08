//! Docker Compose: the databases and caches a project starts in
//! containers, as one suggestion, and the data sources they are.
use super::walk::{expand, parse_env, read_small, Dir, Project};
use super::{suggest, Draft, Role, Tier};
use crate::code::run::Wait;
use crate::db::source::DbKind;
use yaml_rust2::{Yaml, YamlLoader};

/// The names `docker compose` reads without `-f`.
const STANDARD: [&str; 4] = [
    "compose.yaml",
    "compose.yml",
    "docker-compose.yml",
    "docker-compose.yaml",
];

/// A database service of a compose file.
#[derive(Clone, Debug)]
pub(super) struct Service {
    /// The compose file as shown: `docker-compose.yml`, `infra/compose.yaml`.
    pub file: String,
    pub name: String,
    pub kind: DbKind,
    /// The port it is published on, on this machine.
    pub port: Option<u16>,
    /// Its environment, with the variables compose fills in filled in.
    pub env: Vec<(String, String)>,
}

impl Service {
    pub fn var(&self, key: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// What an image is, as shown, and which data source kind it is.
fn infra(image: &str) -> Option<(&'static str, Option<DbKind>)> {
    let base = image.rsplit('/').next().unwrap_or(image);
    let base = base.split([':', '@']).next().unwrap_or(base).to_lowercase();
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| base.starts_with(p));
    Some(
        if starts(&["postgres", "postgis", "timescaledb", "pgvector"]) {
            ("Postgres", Some(DbKind::Postgres))
        } else if starts(&["mongo"]) {
            ("MongoDB", Some(DbKind::MongoDb))
        } else if starts(&["redis"]) {
            ("Redis", Some(DbKind::Redis))
        } else if starts(&["valkey"]) {
            ("Valkey", Some(DbKind::Redis))
        } else if starts(&["keydb"]) {
            ("KeyDB", Some(DbKind::Redis))
        } else if starts(&["dragonfly"]) {
            ("Dragonfly", Some(DbKind::Redis))
        } else if starts(&["mysql"]) {
            ("MySQL", None)
        } else if starts(&["mariadb"]) {
            ("MariaDB", None)
        } else if starts(&["memcached"]) {
            ("Memcached", None)
        } else if starts(&["rabbitmq"]) {
            ("RabbitMQ", None)
        } else if starts(&["elasticsearch"]) {
            ("Elasticsearch", None)
        } else if starts(&["opensearch"]) && !base.contains("dashboards") {
            ("OpenSearch", None)
        } else if starts(&["kafka", "cp-kafka"]) {
            ("Kafka", None)
        } else if starts(&["zookeeper", "cp-zookeeper"]) {
            ("ZooKeeper", None)
        } else if starts(&["minio"]) {
            ("MinIO", None)
        } else if starts(&["localstack"]) {
            ("LocalStack", None)
        } else if starts(&["mailhog"]) {
            ("MailHog", None)
        } else if starts(&["mailpit"]) {
            ("Mailpit", None)
        } else if starts(&["nats"]) {
            ("NATS", None)
        } else if starts(&["clickhouse"]) {
            ("ClickHouse", None)
        } else if starts(&["cassandra"]) {
            ("Cassandra", None)
        } else if starts(&["neo4j"]) {
            ("Neo4j", None)
        } else if starts(&["qdrant"]) {
            ("Qdrant", None)
        } else if starts(&["meilisearch"]) {
            ("Meilisearch", None)
        } else {
            return None;
        },
    )
}

/// A YAML scalar as text.
fn text(value: &Yaml) -> Option<String> {
    match value {
        Yaml::String(s) | Yaml::Real(s) => Some(s.clone()),
        Yaml::Integer(i) => Some(i.to_string()),
        Yaml::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

/// The host port of a `ports` entry: `5432:5432`, `127.0.0.1:5433:5432`,
/// `${PG_PORT:-5432}:5432`, `{ published: 5433, target: 5432 }`.
fn host_port(entry: &Yaml, lookup: &dyn Fn(&str) -> Option<String>) -> Option<u16> {
    if let Some(published) = text(&entry["published"]) {
        return expand(&published, lookup).0.parse().ok();
    }
    let raw = match entry {
        Yaml::String(s) => s.clone(),
        _ => return None,
    };
    let (raw, _) = expand(&raw, lookup);
    let raw = raw.split('/').next().unwrap_or("");
    let raw = match raw.strip_prefix('[') {
        Some(rest) => rest.split_once("]:").map(|(_, r)| r).unwrap_or(rest),
        None => raw,
    };
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() < 2 {
        return None;
    }
    let host = parts[parts.len() - 2];
    host.split('-').next()?.trim().parse().ok()
}

/// "Postgres", "Postgres and Redis", "Postgres, Redis and RabbitMQ".
fn and_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The compose file of `dir`: a standard name, or else the first
/// `docker-compose.*.yml`, preferring a development one.
fn file(dir: &Dir) -> Option<(&str, bool)> {
    if let Some(name) = STANDARD.iter().find(|f| dir.has(f)) {
        return Some((name, true));
    }
    let mut others: Vec<&String> = dir
        .files
        .iter()
        .filter(|f| {
            (f.starts_with("docker-compose.") || f.starts_with("compose."))
                && (f.ends_with(".yml") || f.ends_with(".yaml"))
        })
        .collect();
    others.sort_by_key(|f| !(f.contains("dev") || f.contains("local")));
    others.first().map(|f| (f.as_str(), false))
}

/// The suggestion to start the databases and caches of `dir`'s compose
/// file, and its database services.
pub(super) fn find(project: &Project, dir: &Dir) -> Option<(Option<Draft>, Vec<Service>)> {
    let (name, standard) = file(dir)?;
    let docs = YamlLoader::load_from_str(&dir.read(name)?).ok()?;
    let services = docs.first()?["services"].as_hash()?;
    let shown = dir.shown(name);
    let dotenv = project.env(dir, ".env");
    let lookup = |key: &str| {
        dotenv
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    };
    let folder = dir.rel.as_str();
    let mut found = Vec::new();
    let mut started: Vec<(String, Option<u16>)> = Vec::new();
    let mut shown_names: Vec<String> = Vec::new();
    let mut others = 0;
    for (key, service) in services {
        let Some(service_name) = key.as_str() else {
            continue;
        };
        let image = service["image"].as_str().unwrap_or(service_name);
        let Some((pretty, kind)) = infra(image) else {
            others += 1;
            continue;
        };
        let port = service["ports"]
            .as_vec()
            .and_then(|ports| ports.iter().find_map(|p| host_port(p, &lookup)));
        started.push((service_name.to_owned(), port));
        if !shown_names.iter().any(|n| n == pretty) {
            shown_names.push(pretty.to_owned());
        }
        let Some(kind) = kind else {
            continue;
        };
        let mut env: Vec<(String, String)> = Vec::new();
        let env_files: Vec<String> = match &service["env_file"] {
            Yaml::String(s) => vec![s.clone()],
            Yaml::Array(list) => list
                .iter()
                .filter_map(|e| e.as_str().or_else(|| e["path"].as_str()).map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        };
        for env_file in env_files {
            if let Some(text) = read_small(&dir.path.join(env_file)) {
                env.extend(parse_env(&text));
            }
        }
        match &service["environment"] {
            Yaml::Hash(map) => {
                for (k, v) in map {
                    if let (Some(k), Some(v)) = (k.as_str(), text(v)) {
                        let (value, known) = expand(&v, &lookup);
                        if known {
                            env.push((k.to_owned(), value));
                        }
                    }
                }
            }
            Yaml::Array(list) => {
                for item in list.iter().filter_map(Yaml::as_str) {
                    if let Some((k, v)) = item.split_once('=') {
                        let (value, known) = expand(v, &lookup);
                        if known {
                            env.push((k.to_owned(), value));
                        }
                    }
                }
            }
            _ => {}
        }
        found.push(Service {
            file: shown.clone(),
            name: service_name.to_owned(),
            kind,
            port,
            env,
        });
    }
    let mut draft = Draft::new(
        Tier::Compose,
        "compose",
        "Compose",
        "Docker Compose",
        "docker",
        folder,
    );
    draft.tech.source = shown.clone();
    let prefix = if standard {
        "docker compose".to_owned()
    } else {
        format!("docker compose -f {name}")
    };
    if !started.is_empty() {
        let names: Vec<&str> = started.iter().map(|(n, _)| n.as_str()).collect();
        let described: Vec<String> = started
            .iter()
            .map(|(n, port)| match port {
                Some(port) => format!("{n} ({port})"),
                None => n.clone(),
            })
            .collect();
        let why = if described.len() == 1 {
            format!("service {}", described[0])
        } else {
            format!("services {}", and_list(&described))
        };
        let mut s = suggest(
            "database",
            format!("{prefix} up {}", names.join(" ")),
            folder,
            why,
        );
        s.name = and_list(&shown_names);
        s.ready = started
            .iter()
            .find_map(|(_, port)| *port)
            .map_or(Wait::None, Wait::Port);
        draft.add(Role::Named, s);
    }
    if others > 0 {
        let total = others + started.len();
        let why = if total == 1 {
            "1 service".to_owned()
        } else {
            format!("{total} services")
        };
        let mut s = suggest("package", format!("{prefix} up"), folder, why);
        s.name = "Docker Compose".to_owned();
        s.sure = false;
        draft.add(Role::Named, s);
    }
    Some((Some(draft), found))
}
