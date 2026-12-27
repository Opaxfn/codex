use super::*;
use pretty_assertions::assert_eq;

fn project(title: &str, root: &str, is_no_project: bool) -> Project {
    Project {
        title: title.to_string(),
        root: root.to_string(),
        is_no_project,
    }
}

#[test]
fn projects_are_numbered_and_no_project_is_zero() {
    let commands = to_commands(vec![
        project("No project", "/scratch", /*is_no_project*/ true),
        project("notes", "/code/notes", /*is_no_project*/ false),
        project("webapp", "/code/webapp", /*is_no_project*/ false),
    ]);
    let commands = commands
        .iter()
        .map(|c| (c.name.as_str(), c.description.as_str(), c.id.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        commands,
        vec![
            ("0", "No project", "/scratch"),
            ("1", "notes", "/code/notes"),
            ("2", "webapp", "/code/webapp"),
        ]
    );
}
