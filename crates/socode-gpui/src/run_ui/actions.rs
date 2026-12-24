//! Actions as the footer's menu and the action dialogs see them. An action
//! is one of the project's run configurations (`RunConfig`), saved in its
//! `ProjectRuns` with an icon, run through the user's shell when it was made
//! here, and with a ready check a group can wait for. This module is plain
//! data: which icon an action wears, what a scan's suggestion becomes when it
//! is added, which suggestions are new, and what can be debugged.
use socode_core::{
    code::run::{ProjectRuns, RunConfig, RunGroup, StartOrder, Wait},
    project_scan::{Scan, Suggestion, Technology},
};
use std::path::Path;

/// The icons an action can wear, in picker order; the first is the default.
pub(crate) const ACTION_ICONS: [&str; 10] = [
    "play",
    "test-tube",
    "hammer",
    "rocket",
    "bug",
    "package",
    "globe",
    "database",
    "wand",
    "terminal",
];

/// One of `ACTION_ICONS` by its name, the default one for any other name.
pub(crate) fn icon_of(name: &str) -> &'static str {
    (ACTION_ICONS.iter())
        .find(|icon| **icon == name.trim())
        .copied()
        .unwrap_or(ACTION_ICONS[0])
}

/// A folder as it is saved: relative to the project, without a trailing
/// slash, empty for the project's root.
pub(crate) fn folder(text: &str) -> String {
    let text = text.trim();
    let text = text.strip_prefix("./").unwrap_or(text);
    match text.trim_end_matches(['/', '\\']) {
        "." => String::new(),
        trimmed => trimmed.to_owned(),
    }
}

/// A folder chosen in the picker as the Folder field shows and saves it:
/// empty for the project's root, relative to `project` when inside it, and
/// absolute otherwise.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn chosen_folder(chosen: &Path, project: &str) -> String {
    if !project.is_empty() {
        let project_path = Path::new(project);
        let relative = chosen
            .strip_prefix(project_path)
            .ok()
            .map(Path::to_path_buf)
            .or_else(|| {
                let chosen_real = std::fs::canonicalize(chosen).ok()?;
                let project_real = std::fs::canonicalize(project_path).ok()?;
                chosen_real
                    .strip_prefix(&project_real)
                    .ok()
                    .map(Path::to_path_buf)
            });
        if let Some(relative) = relative {
            return folder(&relative.to_string_lossy());
        }
    }
    chosen.to_string_lossy().into_owned()
}

/// The action a suggestion becomes, not yet saved.
pub(crate) fn from_suggestion(suggestion: &Suggestion) -> RunConfig {
    RunConfig {
        name: suggestion.name.trim().to_owned(),
        command: suggestion.command.trim().to_owned(),
        cwd: folder(&suggestion.folder),
        env: suggestion.env.trim().to_owned(),
        icon: icon_of(&suggestion.icon).to_owned(),
        shell: true,
        ready: suggestion.ready,
        ..RunConfig::default()
    }
}

/// The project has an action with the suggestion's command in its folder.
pub(crate) fn saved_already(runs: &ProjectRuns, suggestion: &Suggestion) -> bool {
    let (command, cwd) = (suggestion.command.trim(), folder(&suggestion.folder));
    (runs.configs.iter()).any(|config| {
        let line = match config.args.trim() {
            "" => config.command.trim().to_owned(),
            args => format!("{} {args}", config.command.trim()),
        };
        line == command && folder(&config.cwd) == cwd
    })
}

/// Every suggestion of the scan the project has not saved, with its
/// technology, in the scan's order.
pub(crate) fn new_suggestions<'a>(
    scan: &'a Scan,
    runs: &ProjectRuns,
) -> Vec<(&'a Technology, &'a Suggestion)> {
    (scan.technologies.iter())
        .flat_map(|tech| tech.suggestions.iter().map(move |s| (tech, s)))
        .filter(|(_, suggestion)| !saved_already(runs, suggestion))
        .collect()
}

/// Adds `config` to `group` at the end. In a group started one after another
/// the member waits for what the action says it is ready at.
pub(crate) fn join(group: &mut RunGroup, config: &RunConfig) -> bool {
    if !group.add_member(&config.id, &config.label()) {
        return false;
    }
    if group.order == StartOrder::Sequential
        && let Some(member) = group.members.last_mut()
    {
        member.wait = config.ready;
    }
    true
}

/// The groups `config` is a member of.
pub(crate) fn groups_of<'a>(runs: &'a ProjectRuns, config: &str) -> Vec<&'a RunGroup> {
    (runs.groups.iter())
        .filter(|group| group.members.iter().any(|member| member.config == config))
        .collect()
}

/// The port an action says it is ready at, which the menu links to.
pub(crate) fn port_of(config: &RunConfig) -> Option<u16> {
    match config.ready {
        Wait::Port(port) if port > 0 => Some(port),
        _ => None,
    }
}

/// What the debugger can start for `config`: a Python command line. An
/// action that runs through the shell is debugged as its plain words, so
/// only a line without pipes, lists or redirections qualifies.
pub(crate) fn debuggable(config: &RunConfig) -> Option<RunConfig> {
    socode_core::code::run::debuggable_python(config)
}

/// The project looks like a Python one: its scan found a Python technology.
pub(crate) fn python_in(scan: &Scan) -> bool {
    (scan.technologies.iter()).any(|tech| {
        let id = tech.id.split(':').next().unwrap_or_default();
        ["python", "django", "flask", "fastapi"].contains(&id)
            || ["python", "django"].contains(&tech.icon.as_str())
    })
}

/// The existing group a suggestion is best added to: the one named like a
/// group the scan suggests for it, else the first, for a server only.
pub(crate) fn group_for(
    scan: &Scan,
    runs: &ProjectRuns,
    suggestion: &Suggestion,
) -> Option<String> {
    if suggestion.ready == Wait::None || runs.groups.is_empty() {
        return None;
    }
    let named = (scan.groups.iter())
        .filter(|group| group.members.contains(&suggestion.name))
        .find_map(|suggested| {
            (runs.groups.iter()).find(|group| group.name.eq_ignore_ascii_case(&suggested.name))
        });
    Some(named.unwrap_or(&runs.groups[0]).id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use socode_core::project_scan::SuggestedGroup;

    fn suggestion(name: &str, command: &str, folder: &str, ready: Wait) -> Suggestion {
        Suggestion {
            name: name.into(),
            icon: "globe".into(),
            command: command.into(),
            folder: folder.into(),
            env: "PORT=5173".into(),
            ready,
            why: "scripts.dev runs vite".into(),
            sure: true,
        }
    }

    #[test]
    fn a_suggestion_becomes_a_shell_action_with_its_icon_folder_and_ready_check() {
        let frontend = suggestion("Frontend", "bun run dev", "frontend/", Wait::Port(5173));
        let config = from_suggestion(&frontend);
        assert_eq!(config.name, "Frontend");
        assert_eq!(config.command, "bun run dev");
        assert_eq!(config.cwd, "frontend");
        assert_eq!(config.env, "PORT=5173");
        assert_eq!(config.icon, "globe");
        assert!(config.shell);
        assert_eq!(config.ready, Wait::Port(5173));
        assert_eq!(port_of(&config), Some(5173));
        assert_eq!(icon_of("nonsense"), "play");
        assert_eq!(folder("./api/"), "api");
        assert_eq!(folder("."), "");
    }

    #[test]
    fn suggestions_with_a_saved_command_and_folder_are_not_new() {
        let scan = Scan {
            technologies: vec![Technology {
                id: "vue".into(),
                name: "Vue".into(),
                icon: "vue".into(),
                folder: "frontend".into(),
                source: "frontend/package.json".into(),
                suggestions: vec![
                    suggestion("Frontend", "bun run dev", "frontend", Wait::Port(5173)),
                    suggestion("Build", "bun run build", "frontend", Wait::None),
                ],
            }],
            ..Scan::default()
        };
        let mut runs = ProjectRuns::default();
        assert_eq!(new_suggestions(&scan, &runs).len(), 2);
        // The same command in another folder is another action.
        runs.add(RunConfig {
            command: "bun run dev".into(),
            ..RunConfig::default()
        });
        assert_eq!(new_suggestions(&scan, &runs).len(), 2);
        runs.add(RunConfig {
            command: "bun run".into(),
            args: "dev".into(),
            cwd: "frontend/".into(),
            ..RunConfig::default()
        });
        let left: Vec<&str> = (new_suggestions(&scan, &runs).iter())
            .map(|(_, s)| s.name.as_str())
            .collect();
        assert_eq!(left, ["Build"]);
    }

    #[test]
    fn a_member_of_a_sequential_group_waits_for_its_ready_check() {
        let mut runs = ProjectRuns::default();
        let id = runs.add(RunConfig {
            name: "Backend".into(),
            command: "make serve".into(),
            ready: Wait::Port(8000),
            ..RunConfig::default()
        });
        let config = runs.get(&id).unwrap().clone();
        let mut group = RunGroup::named("Full stack");
        assert!(join(&mut group, &config));
        assert!(!join(&mut group, &config));
        assert_eq!(group.members[0].wait, Wait::Port(8000));
        let mut parallel = RunGroup {
            order: StartOrder::Parallel,
            ..RunGroup::named("All")
        };
        join(&mut parallel, &config);
        assert_eq!(parallel.members[0].wait, Wait::None);
        runs.add_group(group);
        assert_eq!(groups_of(&runs, &id).len(), 1);
    }

    #[test]
    fn only_plain_python_lines_can_be_debugged() {
        let shell = |command: &str| RunConfig {
            command: command.into(),
            shell: true,
            ..RunConfig::default()
        };
        let plain = debuggable(&shell("$PYTHON -m pytest -q")).unwrap();
        assert!(!plain.shell);
        assert!(debuggable(&shell("python3 manage.py runserver")).is_some());
        assert!(
            debuggable(&shell(
                "./venv3.14/bin/python -m flask run --host=0.0.0.0 --port=5000"
            ))
            .is_some()
        );
        assert!(debuggable(&shell("'venv3.14\\Scripts\\python.exe' app.py")).is_some());
        assert!(debuggable(&shell("\"./my venv/bin/python\" -m pytest")).is_some());
        assert!(debuggable(&shell("./venv3.14/bin/pytest -q")).is_some());
        assert!(debuggable(&shell("python3-config --includes")).is_none());
        assert!(debuggable(&shell("$PYTHON -m pytest | tee log")).is_none());
        assert!(debuggable(&shell("bun run dev")).is_none());
        let typed = RunConfig {
            command: "/venv/bin/python".into(),
            args: "app.py".into(),
            ..RunConfig::default()
        };
        assert_eq!(debuggable(&typed), Some(typed));
    }

    #[test]
    fn a_python_technology_makes_a_python_project() {
        let tech = |id: &str, icon: &str| Technology {
            id: id.into(),
            icon: icon.into(),
            ..Technology::default()
        };
        let scan = |techs: Vec<Technology>| Scan {
            technologies: techs,
            ..Scan::default()
        };
        assert!(python_in(&scan(vec![tech("django:backend", "django")])));
        assert!(python_in(&scan(vec![tech("fastapi", "fastapi")])));
        assert!(!python_in(&scan(vec![
            tech("vue", "vue"),
            tech("rust", "rust")
        ])));
    }

    #[test]
    fn a_server_goes_to_the_group_the_scan_suggests_for_it() {
        let api = suggestion("API", "flask run", "api", Wait::Port(5001));
        let scan = Scan {
            groups: vec![SuggestedGroup {
                name: "Full stack".into(),
                members: vec!["API".into()],
            }],
            ..Scan::default()
        };
        let mut runs = ProjectRuns::default();
        assert_eq!(group_for(&scan, &runs, &api), None);
        let first = runs.add_group(RunGroup::named("Backend only"));
        let full = runs.add_group(RunGroup::named("full stack"));
        assert_eq!(group_for(&scan, &runs, &api), Some(full));
        assert_eq!(group_for(&Scan::default(), &runs, &api), Some(first));
        let build = suggestion("Build", "make", "", Wait::None);
        assert_eq!(group_for(&scan, &runs, &build), None);
    }

    #[test]
    fn a_chosen_folder_is_relative_to_the_project_or_stays_absolute() {
        assert_eq!(chosen_folder(Path::new("/work/shop"), "/work/shop"), "");
        assert_eq!(chosen_folder(Path::new("/work/shop/"), "/work/shop"), "");
        assert_eq!(
            chosen_folder(Path::new("/work/shop/api"), "/work/shop"),
            "api"
        );
        assert_eq!(
            chosen_folder(Path::new("/work/shop/services/billing/"), "/work/shop"),
            "services/billing"
        );
        assert_eq!(
            chosen_folder(Path::new("/work/shop-old"), "/work/shop"),
            "/work/shop-old"
        );
        assert_eq!(
            chosen_folder(Path::new("/work/billing"), "/work/shop"),
            "/work/billing"
        );
        assert_eq!(chosen_folder(Path::new("/"), "/work/shop"), "/");
    }

    #[cfg(unix)]
    #[test]
    fn a_chosen_folder_matches_a_project_opened_through_a_symlink() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real/shop");
        let nested = real.join("services/billing");
        std::fs::create_dir_all(&nested).unwrap();
        let link = temp.path().join("link-shop");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let project = link.to_string_lossy();
        assert_eq!(chosen_folder(&real, &project), "");
        assert_eq!(chosen_folder(&nested, &project), "services/billing");
        let sibling = temp.path().join("real/shop-old");
        std::fs::create_dir_all(&sibling).unwrap();
        assert_eq!(chosen_folder(&sibling, &project), sibling.to_string_lossy());
    }
}
