//! Says in a few words what a shortcut does.

/// Programs whose own name says little.
const KNOWN: [(&str, &str); 9] = [
    ("breadbox", "Search"),
    ("breadclip", "Clipboard history"),
    ("breadpad", "New note"),
    ("breadman", "Notes and tasks"),
    ("breadsearch", "Search files"),
    ("breadhelp", "Help"),
    ("breadbug", "Report a problem"),
    ("breadpaper", "Wallpaper"),
    ("bos-settings", "Settings"),
];

/// What breadd's name for a bread app is to people. Nothing for a name that
/// cannot be one, since it becomes a part of a command.
pub fn bread_app(id: &str) -> Option<String> {
    let known = match id {
        "" => return None,
        "knead" => "The desktop",
        "shell" => "The bar",
        "calc" => "Calculator",
        "edit" => "Text Editor",
        "bin" => "Files",
        "settings" => "Settings",
        "help" => "Help",
        "bakery" | "breadd" => id,
        _ if id.bytes().all(|b| b.is_ascii_lowercase()) => return Some(format!("bread{id}")),
        _ => return None,
    };
    Some(known.to_owned())
}

pub fn capital(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + chars.as_str()
}

/// What a command does, from the command itself.
fn command(line: &str) -> String {
    let line = line.trim().trim_start_matches("bash -c ");
    let mut words = line.split_whitespace();
    let program = words.next().unwrap_or("");
    let program = program.rsplit('/').next().unwrap_or(program);
    let rest: Vec<&str> = words.collect();
    let has = |word: &str| rest.contains(&word);
    if ["breadshot", "hyprshot"].contains(&program) {
        let what = if has("output") || has("active-output") {
            "Screenshot of the screen"
        } else {
            "Screenshot of an area"
        };
        let copied = has("--clipboard-only") || has("-c");
        return if copied {
            "Screenshot to the clipboard".into()
        } else {
            what.into()
        };
    }
    if let Some((_, name)) = KNOWN.iter().find(|(known, _)| *known == program) {
        return (*name).into();
    }
    if program.contains("browser") {
        return "Browser".into();
    }
    capital(&program.replace(['-', '_'], " "))
}

/// The label of a bind, short enough for the sheet of shortcuts.
pub fn say(label: &str) -> String {
    if let Some(line) = label.strip_prefix("Run: ") {
        return command(line);
    }
    let label = match label.strip_prefix("Screenshot: ") {
        Some(rest) => capital(&rest.replace("->", "to")),
        // An app's name in brackets, or a longer explanation.
        None => label.split('(').next().unwrap_or("").to_owned(),
    };
    let label = label
        .replace("the focused window", "window")
        .replace("Exit Hyprland", "Log out");
    let label = label.trim();
    match label.strip_prefix("Open ") {
        Some(app) if KNOWN.iter().any(|(known, _)| *known == app) => command(app),
        _ => label.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bread_apps_have_names() {
        assert_eq!(bread_app("clip").as_deref(), Some("breadclip"));
        assert_eq!(bread_app("edit").as_deref(), Some("Text Editor"));
        assert_eq!(bread_app("a; rm"), None);
        assert_eq!(bread_app("--help"), None);
        assert_eq!(bread_app(""), None);
    }

    #[test]
    fn every_shortcut_says_what_it_does() {
        for (label, said) in [
            ("Run: Zed", "Zed"),
            ("Run: steam", "Steam"),
            ("Run: /home/me/.local/bin/zen-browser-single", "Browser"),
            ("Run: bash -c breadbox", "Search"),
            ("Run: bos-settings", "Settings"),
            ("Open breadhelp", "Help"),
            ("Run: breadshot region --freeze", "Screenshot of an area"),
            ("Run: hyprshot -m output -o ~/P", "Screenshot of the screen"),
            (
                "Run: hyprshot -m window -m region --clipboard-only",
                "Screenshot to the clipboard",
            ),
            ("Roamies: talk (press again to send)", "Roamies: talk"),
            ("Exit Hyprland (log out)", "Log out"),
            ("Move the focused window left", "Move window left"),
            ("Open files (dolphin)", "Open files"),
        ] {
            assert_eq!(say(label), said);
        }
    }
}
