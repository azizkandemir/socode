//! The databases a project points at: connection URLs and variable sets in
//! its `.env` files, the database services of its compose files, and the
//! connections the user's shell set-up opens.
use super::compose::Service;
use super::walk::Project;
use super::{FoundDatabase, Missing};
use crate::db::discover::discover;
use crate::db::source::{DataSource, DbKind};
use std::path::Path;

/// The dotenv files read for connections; `.env.example` and the like
/// hold placeholders, not connections.
const ENV_FILES: [&str; 5] = [
    ".env",
    ".env.local",
    ".env.development",
    ".env.development.local",
    ".env.dev",
];

/// A database found in the project, before it is compared with the rest.
struct Candidate {
    source: DataSource,
    password: Option<String>,
    origin: String,
    /// What to call it when its database has no name.
    name: String,
    /// It connects with no password (`POSTGRES_HOST_AUTH_METHOD=trust`).
    trusted: bool,
    /// From a compose file: left out when anything else names the same
    /// server, which says more about how the project uses it.
    weak: bool,
}

pub(super) fn find(
    project: &Project,
    root: &Path,
    services: &[Service],
    existing: &[DataSource],
) -> Vec<FoundDatabase> {
    let mut candidates = Vec::new();
    for dir in &project.dirs {
        for file in ENV_FILES {
            if !dir.has(file) {
                continue;
            }
            let vars = project.env(dir, file);
            let shown = dir.shown(file);
            from_urls(&vars, &shown, services, &mut candidates);
            from_sets(&vars, &shown, services, &mut candidates);
        }
    }
    candidates.extend(services.iter().filter_map(from_service));
    let place = root.to_string_lossy().into_owned();
    finish(candidates, existing, &place)
}

/// Adds the connections of the user's shell files and running proxies
/// that the project's own did not name already.
pub(super) fn add_shell(found: &mut Vec<FoundDatabase>, home: &Path, existing: &[DataSource]) {
    for shell in discover(home, existing) {
        if found.iter().any(|f| same(&f.source, &shell.source)) {
            continue;
        }
        let mut source = shell.source;
        source.save_password = true;
        let missing = missing(&source, shell.password.as_deref(), false);
        found.push(FoundDatabase {
            source,
            password: shell.password,
            origin: shell.origin,
            missing,
        });
    }
}

/// The parts of a connection URL.
#[derive(Debug, Default, PartialEq)]
struct Url {
    scheme: String,
    user: String,
    password: Option<String>,
    /// As written: `host:port`, or a list for MongoDB.
    hosts: String,
    path: String,
    query: Vec<(String, String)>,
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let byte = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = byte {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_url(text: &str) -> Option<Url> {
    let (scheme, rest) = text.trim().split_once("://")?;
    let (rest, query) = match rest.split_once('?') {
        Some((rest, query)) => (rest, query),
        None => (rest, ""),
    };
    let (userinfo, after) = match rest.rfind('@') {
        Some(at) => (&rest[..at], &rest[at + 1..]),
        None => ("", rest),
    };
    let (hosts, path) = match after.split_once('/') {
        Some((hosts, path)) => (hosts, path),
        None => (after, ""),
    };
    let (user, password) = match userinfo.split_once(':') {
        Some((user, password)) => (decode(user), Some(decode(password))),
        None => (decode(userinfo), None),
    };
    let query = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_owned(), decode(v)))
        .collect();
    Some(Url {
        scheme: scheme.to_lowercase(),
        user,
        password: password.filter(|p| !p.is_empty()),
        hosts: hosts.to_owned(),
        path: decode(path.split('/').next().unwrap_or("")),
        query,
    })
}

fn kind_of(scheme: &str) -> Option<DbKind> {
    if scheme == "mongodb" || scheme == "mongodb+srv" {
        return Some(DbKind::MongoDb);
    }
    match scheme.split('+').next().unwrap_or(scheme) {
        "postgres" | "postgresql" | "postgis" | "pgsql" | "timescale" => Some(DbKind::Postgres),
        "redis" | "rediss" | "valkey" => Some(DbKind::Redis),
        _ => None,
    }
}

/// A host and port as this machine reaches them: a compose service's name
/// becomes the port it is published on.
fn place(host: &str, port: Option<u16>, kind: DbKind, services: &[Service]) -> (String, u16) {
    let default = kind.default_port();
    if let Some(service) = services.iter().find(|s| s.name == host && s.kind == kind) {
        return ("localhost".to_owned(), service.port.unwrap_or(default));
    }
    let host = match host {
        "" | "0.0.0.0" | "host.docker.internal" => "localhost",
        host => host,
    };
    (host.to_owned(), port.unwrap_or(default))
}

fn from_url(text: &str, services: &[Service]) -> Option<(DataSource, Option<String>)> {
    let url = parse_url(text)?;
    let kind = kind_of(&url.scheme)?;
    let mut source = DataSource::new_of(kind, "");
    let many = url.scheme.ends_with("+srv") || url.hosts.contains(',');
    if kind == DbKind::MongoDb && many {
        let user = match &url.user {
            user if user.is_empty() => String::new(),
            user => format!("{user}@"),
        };
        let query: Vec<String> = url.query.iter().map(|(k, v)| format!("{k}={v}")).collect();
        source.uri = format!("{}://{user}{}/{}", url.scheme, url.hosts, url.path);
        if !query.is_empty() {
            source.uri = format!("{}?{}", source.uri, query.join("&"));
        }
        source.host = String::new();
    } else {
        let (host, port) = match url.hosts.strip_prefix('[') {
            Some(rest) => {
                let (host, port) = rest.split_once(']').unwrap_or((rest, ""));
                (host.to_owned(), port.trim_start_matches(':').parse().ok())
            }
            None => match url.hosts.rsplit_once(':') {
                Some((host, port)) => (host.to_owned(), port.parse().ok()),
                None => (url.hosts.clone(), None),
            },
        };
        (source.host, source.port) = place(&host, port, kind, services);
    }
    source.user = url.user.clone();
    source.database = match kind {
        DbKind::Redis if url.path.chars().all(|c| c.is_ascii_digit()) => url.path.clone(),
        DbKind::Redis => String::new(),
        _ => url.path.clone(),
    };
    if kind == DbKind::MongoDb {
        for (key, value) in &url.query {
            match key.as_str() {
                "authSource" => source.auth_source = value.clone(),
                "tls" | "ssl" => source.tls = value == "true",
                _ => {}
            }
        }
    }
    Some((source, url.password))
}

fn from_urls(
    vars: &[(String, String)],
    file: &str,
    services: &[Service],
    out: &mut Vec<Candidate>,
) {
    for (key, value) in vars {
        let Some((source, password)) = from_url(value, services) else {
            continue;
        };
        let name = match source.kind {
            DbKind::Redis => "redis",
            DbKind::MongoDb => "mongodb",
            DbKind::Postgres => "postgres",
        };
        out.push(Candidate {
            source,
            password,
            origin: format!("{file} · {key}"),
            name: name.to_owned(),
            trusted: false,
            weak: false,
        });
    }
}

/// `POSTGRES_HOST`, `PGUSER`, `DB_NAME`, `REDIS_HOST`, … sets.
fn from_sets(
    vars: &[(String, String)],
    file: &str,
    services: &[Service],
    out: &mut Vec<Candidate>,
) {
    let var = |key: &str| {
        vars.iter()
            .rev()
            .find(|(k, v)| k == key && !v.is_empty())
            .map(|(_, v)| v.clone())
    };
    for prefix in ["POSTGRES_", "PG", "DB_", "DATABASE_", "REDIS_"] {
        let get = |suffixes: &[&str]| suffixes.iter().find_map(|s| var(&format!("{prefix}{s}")));
        let host = get(&["HOST", "HOSTNAME", "SERVER"]);
        let port: Option<u16> = get(&["PORT"]).and_then(|p| p.parse().ok());
        let database = get(&["DB", "DATABASE", "NAME", "DBNAME"]);
        let user = get(&["USER", "USERNAME"]);
        let password = get(&["PASSWORD", "PASS"]);
        let kind = match prefix {
            "POSTGRES_" | "PG" => DbKind::Postgres,
            "REDIS_" => DbKind::Redis,
            _ => {
                let engine = get(&["CONNECTION", "ENGINE", "TYPE", "DRIVER", "DIALECT"])
                    .unwrap_or_default()
                    .to_lowercase();
                if engine.contains("postgres") || engine.contains("pgsql") {
                    DbKind::Postgres
                } else if engine.contains("mongo") {
                    DbKind::MongoDb
                } else if engine.is_empty() && port == Some(5432) {
                    DbKind::Postgres
                } else {
                    continue;
                }
            }
        };
        let named = match kind {
            DbKind::Redis => host.is_some(),
            _ => host.is_some() || database.is_some() || user.is_some(),
        };
        // Without a host, the variables are a compose service's settings,
        // which the compose file says more about.
        let in_compose = host.is_none() && services.iter().any(|s| s.kind == kind);
        if !named || in_compose {
            continue;
        }
        let mut source = DataSource::new_of(kind, "");
        (source.host, source.port) = place(host.as_deref().unwrap_or(""), port, kind, services);
        source.user = user.unwrap_or_default();
        source.database = database.unwrap_or_default();
        if kind == DbKind::Redis && !source.database.chars().all(|c| c.is_ascii_digit()) {
            source.database.clear();
        }
        let name = if kind == DbKind::Redis {
            "redis"
        } else {
            "postgres"
        };
        out.push(Candidate {
            source,
            password,
            origin: format!("{file} · {prefix}*"),
            name: name.to_owned(),
            trusted: false,
            weak: false,
        });
    }
}

fn from_service(service: &Service) -> Option<Candidate> {
    let port = service.port?;
    let mut source = DataSource::new_of(service.kind, "");
    source.host = "localhost".to_owned();
    source.port = port;
    let mut trusted = false;
    let password = match service.kind {
        DbKind::Postgres => {
            source.user = service
                .var("POSTGRES_USER")
                .unwrap_or("postgres")
                .to_owned();
            source.database = service
                .var("POSTGRES_DB")
                .map(str::to_owned)
                .unwrap_or_else(|| source.user.clone());
            trusted = service.var("POSTGRES_HOST_AUTH_METHOD") == Some("trust");
            service.var("POSTGRES_PASSWORD")
        }
        DbKind::MongoDb => {
            source.user = service
                .var("MONGO_INITDB_ROOT_USERNAME")
                .unwrap_or_default()
                .to_owned();
            source.database = service
                .var("MONGO_INITDB_DATABASE")
                .unwrap_or_default()
                .to_owned();
            if !source.user.is_empty() {
                source.auth_source = "admin".to_owned();
            }
            service.var("MONGO_INITDB_ROOT_PASSWORD")
        }
        DbKind::Redis => service.var("REDIS_PASSWORD"),
    };
    Some(Candidate {
        source,
        password: password.filter(|p| !p.is_empty()).map(str::to_owned),
        origin: format!("{} · service {}", service.file, service.name),
        name: service.name.clone(),
        trusted,
        weak: true,
    })
}

fn host_key(host: &str) -> String {
    match host.to_lowercase().as_str() {
        "" | "localhost" | "127.0.0.1" | "::1" | "0.0.0.0" => "localhost".to_owned(),
        host => host.to_owned(),
    }
}

/// The same server: kind, host and port (or connection string).
fn same_server(a: &DataSource, b: &DataSource) -> bool {
    a.kind == b.kind
        && if a.uri.is_empty() && b.uri.is_empty() {
            host_key(&a.host) == host_key(&b.host) && a.port == b.port
        } else {
            a.uri == b.uri
        }
}

/// The same server and database; a Redis server is one source whatever
/// database index each user picks.
fn same(a: &DataSource, b: &DataSource) -> bool {
    same_server(a, b) && (a.kind == DbKind::Redis || a.database.eq_ignore_ascii_case(&b.database))
}

/// What `source` lacks before it can connect.
fn missing(source: &DataSource, password: Option<&str>, trusted: bool) -> Vec<Missing> {
    let mut missing = Vec::new();
    match source.kind {
        DbKind::Postgres => {
            if source.database.is_empty() {
                missing.push(Missing::Database);
            }
            if source.user.is_empty() {
                missing.push(Missing::User);
            }
            if password.is_none() && !trusted {
                missing.push(Missing::Password);
            }
        }
        DbKind::MongoDb => {
            if !source.user.is_empty() && password.is_none() {
                missing.push(Missing::Password);
            }
        }
        DbKind::Redis => {}
    }
    missing
}

fn finish(
    candidates: Vec<Candidate>,
    existing: &[DataSource],
    project: &str,
) -> Vec<FoundDatabase> {
    let mut kept: Vec<Candidate> = Vec::new();
    for candidate in candidates {
        let source = &candidate.source;
        if existing.iter().any(|e| same(e, source))
            || kept.iter().any(|k| same(&k.source, source))
            || (candidate.weak && kept.iter().any(|k| same_server(&k.source, source)))
        {
            continue;
        }
        kept.push(candidate);
    }
    let mut names: Vec<String> = existing.iter().map(|e| e.name.to_lowercase()).collect();
    kept.into_iter()
        .map(|mut c| {
            let base = if c.source.database.is_empty() || c.source.kind == DbKind::Redis {
                c.name.clone()
            } else {
                c.source.database.clone()
            };
            let name = std::iter::once(base.clone())
                .chain((2..).map(|n| format!("{base} {n}")))
                .find(|n| !names.contains(&n.to_lowercase()))
                .unwrap_or(base);
            names.push(name.to_lowercase());
            c.source.name = name;
            c.source.save_password = true;
            c.source.projects = vec![project.to_owned()];
            let missing = missing(&c.source, c.password.as_deref(), c.trusted);
            FoundDatabase {
                source: c.source,
                password: c.password,
                origin: c.origin,
                missing,
            }
        })
        .collect()
}
