use super::*;
use pretty_assertions::assert_eq;

fn projects() -> Vec<ServiceTierCommand> {
    [
        ("0", "No project", "/scratch"),
        ("1", "notes", "/code/notes"),
        ("2", "webapp", "/code/webapp"),
    ]
    .map(|(name, title, root)| ServiceTierCommand {
        id: root.to_string(),
        name: name.to_string(),
        description: title.to_string(),
    })
    .to_vec()
}

fn page(width: u16, height: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, height);
    let mut buffer = Buffer::empty(area);
    let mut animation = EmptyStateAnimation::default();
    animation.start_fresh();
    animation.set_folder("/code/notes".to_string());
    let next = animation.render_page(
        &projects(),
        "devbox",
        area,
        &mut buffer,
        MotionMode::Reduced,
    );
    assert_eq!(next, None);
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim()
                .to_string()
        })
        .filter(|line| !line.is_empty())
        .collect()
}

fn is_logo(line: &str) -> bool {
    line.chars()
        .all(|c| c == ' ' || ('\u{2800}'..='\u{28ff}').contains(&c))
}

#[test]
fn projects_follow_the_logo() {
    let page = page(/*width*/ 100, /*height*/ 40);
    let logo_rows = page.iter().take_while(|line| is_logo(line)).count();
    assert!(logo_rows >= 12, "{page:#?}");
    let list = page[logo_rows..]
        .iter()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>();
    assert_eq!(
        list,
        vec![
            "Projects",
            "No project /0",
            "devbox · chat without a project",
            "notes /1",
            "devbox · /code/notes",
            "webapp /2",
            "devbox · /code/webapp",
        ]
    );
}

#[test]
fn small_windows_keep_the_projects() {
    let list = page(/*width*/ 40, /*height*/ 5);
    assert_eq!(list.len(), 4, "{list:#?}");
    assert!(list[3].starts_with("webapp"));
    // Anything smaller must still draw without failing.
    for (width, height) in [(1, 1), (5, 3), (12, 30), (200, 2)] {
        page(width, height);
    }
}
