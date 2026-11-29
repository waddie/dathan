# Changelog

## v0.11.0 (2026-11-29)

### Changed

- Input with no detectable language is output as plain text instead of
  erroring, as Helix does. `--lang text` forces this

## v0.10.0 (2026-10-21)

### Added

- `DATHAN_LANGUAGES` env var, the fallback for `--languages`

## v0.9.0 (2026-08-07)

### Added

- `-V` / `--version`
- `FILE` accepts several paths, concatenated in order like `cat`. Each is
  detected separately, so mixed languages highlight per file

### Changed

- Repeating an option is no longer an error; the last occurrence wins.
  `--runtime` still accumulates

## v0.6.3 (2026-06-18)

### Fixed

- Suppress redundant newline

## v0.6.2 (2026-06-18)

### Added

- Scope emitted CSS under `.dathan`

## v0.6.1 (2026-06-17)

### Fixed

- `terminal` backgrounds extend to line end

## v0.6.0 (2026-06-17)

### Added

- `--theme` now accepts a bare theme name (e.g. `--theme acid`) resolved against
  the runtime `themes/` dirs, in addition to a path to a `theme.toml`

## v0.5.0 (2026-06-17)

### Added

- `--inline` is now a modifier for the class-based formats (`html`,
  `edn-hiccup`, `json-hiccup`)

### Removed

- Dedicated `html-inline` format

## v0.4.0 (2026-06-17)

### Added

- `html-inline` backend: outputs style attributes instead of classes
- `json-hiccup` backend: JSON formatted Hiccup with classes
- `terminal`: ANSI escape codes

### Changed

- `terminal` is now the default.
