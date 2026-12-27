//! Holds the documentation of the website (`website/docs`) against the
//! command line: what it shows can be typed, and nothing is left out.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use clap::{Arg, CommandFactory as _, Parser as _};

use super::Cli;

const DOCS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../website/docs");

fn page(name: &str) -> String {
    let path = Path::new(DOCS).join(name);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn pages() -> BTreeMap<String, String> {
    fs::read_dir(DOCS)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .map(|name| (name.clone(), page(&name)))
        .collect()
}

/// What stands in backticks.
fn code(markdown: &str) -> impl Iterator<Item = &str> {
    markdown.split('`').skip(1).step_by(2)
}

/// Whether a text names an option or a variable, as in `--app <name>` or
/// `HAVN_URL`: the whole of it, since `--token` begins as `--to` does.
fn names(markdown: &str, name: &str) -> bool {
    code(markdown).any(|code| code.split([' ', '=']).next() == Some(name))
}

/// The lines of a page's `sh` blocks. One that ends in `\` goes on in the next.
fn shell_lines(markdown: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut inside = false;
    let mut begun = String::new();
    for line in markdown.lines() {
        let line = line.trim();
        if line.starts_with("```") {
            inside = !inside && line == "```sh";
        } else if inside {
            match line.strip_suffix('\\') {
                Some(part) => begun.push_str(part),
                None => lines.push(std::mem::take(&mut begun) + line),
            }
        }
    }
    lines
}

/// Splits a line as a shell does, as far as the documentation needs it:
/// quotes keep words together, and a comment, a pipe, a redirection or the
/// next command ends it.
fn commands(line: &str) -> Vec<Vec<String>> {
    let mut commands = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in line.chars().chain([' ']) {
        match (quote, c) {
            (Some(open), _) if open == c => quote = None,
            (Some(_), _) => word.get_or_insert_default().push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, '#') if word.is_none() => break,
            (None, '|' | ';' | '&') => {
                commands.last_mut().unwrap().extend(word.take());
                commands.push(Vec::new());
            }
            (None, c) if c.is_whitespace() => {
                commands.last_mut().unwrap().extend(word.take());
            }
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    commands
}

/// The words after `havn`, when that is what is run: also after `sudo`, and
/// by its path. Variables that are set for it become the options they stand
/// for.
fn havn(words: &[String]) -> Option<Vec<String>> {
    let program = words
        .iter()
        .position(|word| word != "sudo" && !word.contains('='))?;
    let (before, words) = words.split_at(program);
    let name = words[0].rsplit(['/', '\\']).next()?;
    if name != "havn" && name != "havn.exe" {
        return None;
    }
    let mut words: Vec<String> = words
        .iter()
        .take_while(|word| *word != ">")
        .cloned()
        .collect();
    let cli = Cli::command();
    let command = words.iter().find_map(|word| cli.find_subcommand(word));
    let args: Vec<&Arg> = command
        .into_iter()
        .chain([&cli])
        .flat_map(|command| command.get_arguments())
        .collect();
    for (name, value) in before.iter().filter_map(|word| word.split_once('=')) {
        let arg = args
            .iter()
            .find(|arg| arg.get_env().is_some_and(|env| env == name));
        if let Some(long) = arg.and_then(|arg| arg.get_long()) {
            words.extend([format!("--{long}"), value.to_owned()]);
        }
    }
    Some(words)
}

#[test]
fn every_command_the_documentation_shows_is_one() {
    let cli = Cli::command();
    let mut shown = 0;
    let mut wrong = Vec::new();
    for (name, markdown) in pages() {
        for line in shell_lines(&markdown) {
            for command in commands(&line).iter().filter_map(|words| havn(words)) {
                shown += 1;
                if let Err(error) = Cli::try_parse_from(command) {
                    // Help and the version end the parsing too.
                    if error.use_stderr() {
                        wrong.push(format!("{name}: `{line}`: {error}"));
                    }
                }
            }
        }
        // In a sentence a command may be cut short, but its name is right.
        for code in code(&markdown) {
            let named = code
                .strip_prefix("havn ")
                .and_then(|rest| rest.split_whitespace().find(|word| !word.starts_with('-')));
            if named.is_some_and(|name| name.contains(':') && cli.find_subcommand(name).is_none()) {
                wrong.push(format!("{name}: `{code}` is no command"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(shown > 100, "only {shown} commands were found");
}

fn long_options<'a>(args: impl Iterator<Item = &'a Arg>) -> Vec<String> {
    args.filter(|arg| !arg.is_hide_set())
        .filter_map(|arg| arg.get_long())
        .filter(|name| !["help", "version"].contains(name))
        .map(|name| format!("--{name}"))
        .collect()
}

/// `cli.md` has a heading for each command, such as `### havn ps:scale`, and
/// names its options below it. Options of many commands are explained once,
/// before the first of them.
#[test]
fn the_reference_has_every_command_and_option() {
    let reference = page("cli.md");
    let (shared, commands) = reference.split_once("\n### ").unwrap_or((&reference, ""));
    let sections: BTreeMap<&str, &str> = commands
        .split("\n### ")
        .filter_map(|section| section.split_once('\n'))
        .map(|(heading, text)| (heading.trim(), text))
        .collect();
    let cli = Cli::command();
    let mut missing = Vec::new();
    for command in cli
        .get_subcommands()
        .filter(|command| !command.is_hide_set())
    {
        let heading = format!("havn {}", command.get_name());
        let Some(text) = sections.get(heading.as_str()) else {
            missing.push(format!("there is no heading `### {heading}`"));
            continue;
        };
        for option in long_options(command.get_arguments()) {
            if !names(text, &option) && !names(shared, &option) {
                missing.push(format!("{heading}: `{option}` is not explained"));
            }
        }
    }
    for heading in sections.keys() {
        let name = heading.strip_prefix("havn ").unwrap_or(heading);
        if cli.find_subcommand(name).is_none() {
            missing.push(format!("`### {heading}` is no command"));
        }
    }
    for option in long_options(cli.get_arguments()) {
        if !names(shared, &option) {
            missing.push(format!("`{option}` is not explained before the commands"));
        }
    }
    assert!(missing.is_empty(), "docs/cli.md:\n{}", missing.join("\n"));
}

#[test]
fn the_settings_page_names_every_option_and_variable_of_the_server() {
    let settings = page("settings.md");
    let cli = Cli::command();
    let server = cli.find_subcommand("server").unwrap();
    let variables = server
        .get_arguments()
        .filter_map(|arg| arg.get_env())
        .map(|name| name.to_string_lossy().into_owned());
    let missing: Vec<String> = long_options(server.get_arguments())
        .into_iter()
        .chain(variables)
        .filter(|name| !names(&settings, name))
        .collect();
    assert!(missing.is_empty(), "docs/settings.md: {missing:?}");
}

#[test]
fn a_name_is_not_found_in_a_longer_one() {
    let text = "`--token <token>` or `HAVN_URL=…`, and `--yes`";
    for name in ["--token", "HAVN_URL", "--yes"] {
        assert!(names(text, name), "{name}");
    }
    for name in ["--to", "HAVN", "or"] {
        assert!(!names(text, name), "{name}");
    }
}

#[test]
fn a_shell_line_is_read_as_a_shell_reads_it() {
    let read = |line: &str| -> Vec<Vec<String>> {
        commands(line)
            .iter()
            .filter_map(|words| havn(words))
            .collect()
    };
    assert_eq!(
        read("LANG=C HAVN_TOKEN=x sudo ./havn ps:add shop worker \"bin/work # 1\"  # two"),
        [[
            "./havn",
            "ps:add",
            "shop",
            "worker",
            "bin/work # 1",
            "--token",
            "x"
        ]]
    );
    assert_eq!(
        read("echo havn | havn key:export > key.txt && havn fleet"),
        [["havn", "key:export"], ["havn", "fleet"]]
    );
    assert!(read("git push havn main").is_empty());
}
