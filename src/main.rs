//! dathan - highlight source code to HTML, Hiccup (EDN/JSON), or ANSI terminal
//! output using Helix's tree-sitter grammars and queries.

mod backend;
mod grammar;
mod highlight;
mod languages;
mod queries;
mod runtime;
mod style;
mod theme;

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use clap::{Parser, ValueEnum};

use backend::{Backend, EdnHiccupBackend, HtmlBackend, JsonHiccupBackend, Styler, TerminalBackend};
use languages::Loader;
use runtime::{Runtime, home_dir};
use theme::Theme;

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Format {
    /// ANSI terminal escape codes (theme-aware).
    Terminal,
    Html,
    EdnHiccup,
    JsonHiccup,
}

#[derive(Parser)]
#[command(
    name = "dathan",
    version = concat!("v", env!("CARGO_PKG_VERSION")),
    // Repeating an option overrides the earlier occurrence rather than erroring;
    // `--runtime` is an Append arg and keeps accumulating.
    args_override_self = true,
    about = "Highlight code to HTML, Hiccup (EDN/JSON), or ANSI terminal output via Helix grammars"
)]
struct Cli {
    /// Source files to highlight, concatenated in order (reads from stdin if
    /// omitted).
    file: Vec<PathBuf>,

    /// Output format.
    #[arg(long, value_enum, default_value = "terminal")]
    format: Format,

    /// For the class-based formats (html, edn-hiccup, json-hiccup), emit
    /// theme-resolved inline `style`s instead of `class`es.
    #[arg(long)]
    inline: bool,

    /// Override detected language by name (e.g. `rust`).
    #[arg(long)]
    lang: Option<String>,

    /// Extra runtime root(s); highest priority. May be repeated.
    #[arg(long)]
    runtime: Vec<PathBuf>,

    /// Path to a languages.toml (defaults to the Helix source/user config).
    #[arg(long, env = "DATHAN_LANGUAGES")]
    languages: Option<PathBuf>,

    /// Theme to use: a path to a theme.toml, or a bare name (e.g. `acid`)
    /// resolved against the runtime `themes/` dirs.
    #[arg(long)]
    theme: Option<PathBuf>,

    /// Emit a CSS stylesheet from the theme and exit (ignores FILE).
    #[arg(long)]
    emit_css: bool,

    /// Output file (default: stdout).
    #[arg(short, long)]
    output: Option<PathBuf>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let rt = Runtime::new(&cli.runtime);

    if cli.emit_css {
        let theme_path = resolve_theme(&cli, &rt)?;
        let theme_dirs = theme_dirs(&theme_path, &rt);
        let css = theme::load_css(&theme_path, &theme_dirs)?;
        return write_output(cli.output.as_deref(), &css);
    }

    if cli.inline && cli.format == Format::Terminal {
        return Err(anyhow!(
            "--inline applies only to the class-based formats (html, edn-hiccup, json-hiccup)"
        ));
    }

    // Read every input up front so a missing file fails before any grammar or
    // theme work. `None` is stdin, which has no name to detect a language from.
    let inputs: Vec<(Option<&Path>, String)> = if cli.file.is_empty() {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("reading from stdin")?;
        vec![(None, buf)]
    } else {
        cli.file
            .iter()
            .map(|path| {
                let source = std::fs::read_to_string(path)
                    .with_context(|| format!("reading {}", path.display()))?;
                Ok((Some(path.as_path()), source))
            })
            .collect::<Result<_>>()?
    };

    let merged = load_languages(&cli)?;

    // Build the backend before the loader consumes `rt`; the theme-aware
    // backends need the runtime to locate themes.
    let mut backend: Box<dyn Backend> = match cli.format {
        Format::Terminal => Box::new(TerminalBackend::new(load_theme(&cli, &rt)?)),
        Format::Html => Box::new(HtmlBackend::new(make_styler(&cli, &rt)?)),
        Format::EdnHiccup => Box::new(EdnHiccupBackend::new(make_styler(&cli, &rt)?)),
        Format::JsonHiccup => Box::new(JsonHiccupBackend::new(make_styler(&cli, &rt)?)),
    };

    let loader = Loader::new(rt, merged)?;

    // One document, each input highlighted as its own language: the backend
    // writes its container once, and the driver leaves no state between calls.
    for (file, source) in &inputs {
        match detect_language(&loader, &cli, *file, source)? {
            Some(lang) => highlight::highlight(&loader, lang, source, backend.as_mut())?,
            None => highlight::plain(source, backend.as_mut()),
        }
    }
    let rendered = backend.finish();

    write_output(cli.output.as_deref(), &rendered)
}

/// Helix's name for a buffer with no detected language.
const PLAIN_TEXT: &str = "text";

/// Pick the language for one input. `None` means plain text: nothing was
/// detected, or `--lang text` was given without a registry entry by that name.
/// An unknown `--lang` is still an error.
fn detect_language(
    loader: &Loader,
    cli: &Cli,
    file: Option<&Path>,
    source: &str,
) -> Result<Option<tree_house::Language>> {
    if let Some(name) = &cli.lang {
        return match loader.language_for_name(name) {
            Some(lang) => Ok(Some(lang)),
            None if name == PLAIN_TEXT => Ok(None),
            None => Err(anyhow!("unknown language '{name}'")),
        };
    }
    Ok(file
        .and_then(|f| loader.language_for_filename(f))
        .or_else(|| {
            let first_line = source.lines().next().unwrap_or_default();
            loader.language_for_shebang(first_line)
        }))
}

/// Load the base `languages.toml` (`--languages` or `$DATHAN_LANGUAGES`, else
/// the `$HELIX_RUNTIME`-adjacent config, else the user config) and, unless the user config is itself
/// the base, merge it over the base by language name, mirroring how Helix layers
/// user config on the default.
fn load_languages(cli: &Cli) -> Result<toml::Value> {
    let user_path = home_dir().map(|h| h.join(".config/helix/languages.toml"));

    // A full base `languages.toml` sits next to a Helix runtime tree (as in a
    // source checkout referenced by `$HELIX_RUNTIME`); the user config is an
    // overlay merged over it, so prefer the runtime-adjacent base when present.
    let env_base = std::env::var_os("HELIX_RUNTIME")
        .and_then(|rt| Path::new(&rt).parent().map(|p| p.join("languages.toml")));

    let base_path = cli
        .languages
        .clone()
        .or_else(|| first_existing([env_base, user_path.clone()]))
        .ok_or_else(|| anyhow!("no languages.toml found; pass --languages <path>"))?;

    let base = std::fs::read_to_string(&base_path)
        .with_context(|| format!("reading {}", base_path.display()))?;

    // Overlay the user config unless it is already the base we loaded.
    let overlay = match user_path {
        Some(path) if path.exists() && path != base_path => Some(
            std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?,
        ),
        _ => None,
    };

    languages::merge_configs(&base, overlay.as_deref())
}

/// Build the [`Styler`] for a class-based backend: inline theme-resolved styles
/// when `--inline` is set, otherwise hierarchical classes.
fn make_styler(cli: &Cli, rt: &Runtime) -> Result<Styler> {
    if cli.inline {
        Ok(Styler::Inline(load_theme(cli, rt)?))
    } else {
        Ok(Styler::Classes)
    }
}

/// Load the theme for a theme-aware backend, falling back to the bundled
/// `default` theme when none is configured. An explicitly requested theme that
/// cannot be read is an error.
fn load_theme(cli: &Cli, rt: &Runtime) -> Result<Theme> {
    match resolve_theme(cli, rt) {
        Ok(path) => {
            let dirs = theme_dirs(&path, rt);
            Theme::load(&path, &dirs)
        }
        // Only fall back when no theme was requested; a --theme that cannot
        // be resolved is an error.
        Err(_) if cli.theme.is_none() => Ok(Theme::bundled_default()),
        Err(e) => Err(e),
    }
}

fn resolve_theme(cli: &Cli, rt: &Runtime) -> Result<PathBuf> {
    if let Some(theme) = &cli.theme {
        // An explicit path that exists on disk wins.
        if theme.exists() {
            return Ok(theme.clone());
        }
        // Otherwise treat it as a bare name and look up `<name>.toml` in the
        // runtime `themes/` dirs, mirroring Helix (e.g. `--theme acid`).
        let filename = format!("{}.toml", theme.display());
        let candidates = runtime_theme_dirs(rt)
            .into_iter()
            .map(|dir| Some(dir.join(&filename)));
        return first_existing(candidates)
            .ok_or_else(|| anyhow!("theme not found by path or name: {}", theme.display()));
    }
    // A theme bundled alongside any runtime root's parent.
    let candidates = rt
        .roots()
        .iter()
        .map(|root| root.parent().map(|p| p.join("theme.toml")));
    first_existing(candidates).ok_or_else(|| anyhow!("no theme.toml found; pass --theme <path>"))
}

/// The `themes/` dirs to search for a theme by name, in priority order:
/// `--runtime` overrides' `themes/`, then the user config themes dir, then the
/// remaining runtime roots' `themes/` (config runtime, then `$HELIX_RUNTIME`).
fn runtime_theme_dirs(rt: &Runtime) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for root in rt.override_roots() {
        dirs.push(root.join("themes"));
    }
    if let Some(home) = home_dir() {
        dirs.push(home.join(".config/helix/themes"));
    }
    for root in rt.config_roots() {
        dirs.push(root.join("themes"));
    }
    dirs
}

/// Directories to search for parent themes referenced via `inherits`, in
/// priority order: the selected theme's own directory, then the runtime
/// `themes/` dirs (see `runtime_theme_dirs`), mirroring Helix.
fn theme_dirs(theme_path: &Path, rt: &Runtime) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(parent) = theme_path.parent() {
        dirs.push(parent.to_path_buf());
    }
    dirs.extend(runtime_theme_dirs(rt));
    dirs.retain(|p| p.is_dir());
    dirs.dedup();
    dirs
}

fn first_existing<I>(candidates: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = Option<PathBuf>>,
{
    candidates.into_iter().flatten().find(|p| p.exists())
}

fn write_output(output: Option<&Path>, content: &str) -> Result<()> {
    if let Some(path) = output {
        std::fs::write(path, content).with_context(|| format!("writing {}", path.display()))
    } else {
        print!("{content}");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use clap::CommandFactory;
    use clap::error::ErrorKind;

    // Parsing reads `$DATHAN_LANGUAGES`, so it takes the env lock like any
    // other environment reader.
    fn parse(args: &[&str]) -> Cli {
        let _env = crate::runtime::env_lock();
        Cli::try_parse_from(args).unwrap()
    }

    /// `Cli` is not `Debug`, so `unwrap_err` is unavailable.
    fn parse_err(args: &[&str]) -> clap::Error {
        let _env = crate::runtime::env_lock();
        match Cli::try_parse_from(args) {
            Ok(_) => panic!("expected a parse error for {args:?}"),
            Err(e) => e,
        }
    }

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn version_flag() {
        let expected = concat!("v", env!("CARGO_PKG_VERSION"));
        for arg in ["--version", "-V"] {
            let err = parse_err(&["dathan", arg]);
            assert_eq!(err.kind(), ErrorKind::DisplayVersion);
            assert!(err.to_string().contains(expected), "{arg}: {err}");
        }
        // `-v` stays free for a future --verbose.
        assert_eq!(
            parse_err(&["dathan", "-v"]).kind(),
            ErrorKind::UnknownArgument
        );
    }

    #[test]
    fn languages_env_is_the_fallback_for_the_flag() {
        let _env = crate::runtime::env_lock();
        let _guard = crate::runtime::EnvGuard::set("DATHAN_LANGUAGES", "/env/languages.toml");

        let cli = Cli::try_parse_from(["dathan"]).unwrap();
        assert_eq!(
            cli.languages.as_deref(),
            Some(Path::new("/env/languages.toml"))
        );

        let cli = Cli::try_parse_from(["dathan", "--languages", "/flag/languages.toml"]).unwrap();
        assert_eq!(
            cli.languages.as_deref(),
            Some(Path::new("/flag/languages.toml"))
        );
    }

    #[test]
    fn repeated_options_take_the_last() {
        let cli = parse(&["dathan", "--lang", "rust", "--lang", "python"]);
        assert_eq!(cli.lang.as_deref(), Some("python"));

        let cli = parse(&["dathan", "--format", "html", "--format", "terminal"]);
        assert!(cli.format == Format::Terminal);

        let cli = parse(&["dathan", "--inline", "--inline"]);
        assert!(cli.inline);

        let cli = parse(&["dathan", "-o", "a.html", "--output", "b.html"]);
        assert_eq!(cli.output, Some(PathBuf::from("b.html")));
    }

    #[test]
    fn repeated_runtime_accumulates() {
        let cli = parse(&["dathan", "--runtime", "a", "--runtime", "b"]);
        assert_eq!(cli.runtime, [PathBuf::from("a"), PathBuf::from("b")]);
    }

    #[test]
    fn multiple_files() {
        let cli = parse(&["dathan", "a.rs", "b.py"]);
        assert_eq!(cli.file, [PathBuf::from("a.rs"), PathBuf::from("b.py")]);

        // No files means stdin.
        assert!(parse(&["dathan"]).file.is_empty());
    }
}
