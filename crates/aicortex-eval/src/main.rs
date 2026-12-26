//! `aicortex-eval`: run the corpus, check it against the baseline, print a new
//! baseline, or measure recall over a curation cycle (spec 040 B-4, B-5, AC-5).
//!
//! The embedding model is configured by the same `AICORTEX_EMBED_*` variables
//! as the server, and must be the local provider: nothing here downloads or
//! calls anything. Exit codes are 0 for a pass, 1 for a regression or an
//! overrun time budget, and 3 when nothing could be measured.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use aicortex_embed::{EmbeddingConfig, EmbeddingProvider, NoTransport};
use aicortex_eval::report::{Baseline, Comparison};
use aicortex_eval::runner::{Profile, run};
use aicortex_eval::{Corpus, JudgeKind, curation};
use rahi_types::{Error, Sub};

const USAGE: &str = "\
usage: aicortex-eval run      --corpus <name> [options]
       aicortex-eval check    --corpus <name> [options]
       aicortex-eval cycle    --corpus <name> [options]
       aicortex-eval baseline --corpus <name> --commit <id> --date <YYYY-MM-DD> [options]

options:
  --config <profile>  the recall profile (default: default)
  --root <dir>        holds golden/ and baselines/ (default: eval)
  --out <dir>         where the reports are written (default: target/eval)";

#[derive(Clone, Debug, PartialEq, Eq)]
enum Verb {
    Run,
    Check,
    Cycle,
    Baseline { commit: String, date: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Arguments {
    verb: Verb,
    corpus: String,
    config: String,
    root: PathBuf,
    out: PathBuf,
}

/// A name that is safe as one path component.
fn name(flag: &str, value: &str) -> Result<String, String> {
    let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    if value.is_empty() || !value.bytes().all(plain) {
        return Err(format!("{flag} is lowercase letters, digits and hyphens"));
    }
    Ok(value.to_owned())
}

fn parse(arguments: &[String]) -> Result<Arguments, String> {
    let (verb, rest) = arguments.split_first().ok_or("no command")?;
    let mut flags = BTreeMap::new();
    let mut rest = rest.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or(format!("{flag} has no value"))?;
        if flags.insert(flag.as_str(), value.as_str()).is_some() {
            return Err(format!("{flag} is given twice"));
        }
    }
    let verb = match verb.as_str() {
        "run" => Verb::Run,
        "check" => Verb::Check,
        "cycle" => Verb::Cycle,
        "baseline" => Verb::Baseline {
            commit: flags
                .remove("--commit")
                .ok_or("--commit is needed")?
                .to_owned(),
            date: flags.remove("--date").ok_or("--date is needed")?.to_owned(),
        },
        other => return Err(format!("unknown command {other}")),
    };
    let corpus = name(
        "--corpus",
        flags.remove("--corpus").ok_or("--corpus is needed")?,
    )?;
    let config = name("--config", flags.remove("--config").unwrap_or("default"))?;
    let root = PathBuf::from(flags.remove("--root").unwrap_or("eval"));
    let out = PathBuf::from(flags.remove("--out").unwrap_or("target/eval"));
    if let Some(flag) = flags.keys().next() {
        return Err(format!("unknown option {flag}"));
    }
    Ok(Arguments {
        verb,
        corpus,
        config,
        root,
        out,
    })
}

/// Hold a corpus to what a baseline may rest on (B-1, B-8, D-11, D-14).
fn committable(corpus: &Corpus) -> Result<(), Error> {
    let uncovered = corpus.uncovered();
    let unreviewed = corpus.unreviewed();
    if uncovered.is_empty() && unreviewed.is_empty() {
        return Ok(());
    }
    let agents = corpus
        .queries()
        .values()
        .filter(|query| query.judgment.judged_by.kind == JudgeKind::Agent)
        .count();
    Err(Error::Validation(format!(
        "no baseline may rest on this corpus: categories without a query {uncovered:?}; \
         judgments the owner has not reviewed ({agents} are agent drafts) {unreviewed:?}"
    )))
}

fn write(path: &Path, text: &str) -> Result<(), Error> {
    std::fs::write(path, text)
        .map_err(|error| Error::Io(format!("cannot write {}: {error}", path.display())))
}

fn create(directory: &Path) -> Result<(), Error> {
    std::fs::create_dir_all(directory)
        .map_err(|error| Error::Io(format!("cannot create {}: {error}", directory.display())))
}

/// The baseline at `path`, when there is one.
fn baseline(path: &Path) -> Result<Option<Baseline>, Error> {
    match std::fs::read_to_string(path) {
        Ok(text) => Baseline::parse(&text).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::Io(format!(
            "cannot read {}: {error}",
            path.display()
        ))),
    }
}

async fn provider() -> Result<impl EmbeddingProvider, Error> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let config = EmbeddingConfig::from_env(&env)?;
    if !matches!(config, EmbeddingConfig::Local(_)) {
        return Err(Error::Config(
            "an evaluation is hermetic (B-4): configure the local embedding provider".to_owned(),
        ));
    }
    config
        .boot(None, &Sub::new("aicortex-eval"), NoTransport)
        .await?
        .ok_or_else(|| Error::Config("no embedding provider is configured".to_owned()))
}

/// Recall before and after a curation cycle. `Ok(false)` is a loss (AC-5).
async fn cycle(corpus: &Corpus, arguments: &Arguments, profile: &Profile) -> Result<bool, Error> {
    let measured = curation::cycle(corpus, profile, provider().await?).await?;
    let out = arguments.out.join(&profile.name);
    create(&out)?;
    write(
        &out.join("curation.toml"),
        &measured.to_toml(&arguments.corpus, &profile.name),
    )?;
    println!("the report is in {}", out.display());
    let passed = measured.passed();
    if !passed {
        let (before, after) = measured.means();
        eprintln!("recall at 5, 10 and 20 fell from {before:?} to {after:?}");
    }
    Ok(passed)
}

/// Do what was asked. `Ok(false)` is a measured failure.
async fn execute(arguments: &Arguments) -> Result<bool, Error> {
    let profile = Profile::named(&arguments.config)
        .ok_or_else(|| Error::Config(format!("no profile named {}", arguments.config)))?;
    let corpus = Corpus::load(&arguments.root.join("golden").join(&arguments.corpus))
        .map_err(|error| Error::Validation(error.to_string()))?;
    let path = arguments
        .root
        .join("baselines")
        .join(format!("{}.toml", profile.name));
    // Everything that can refuse does so before the instance is booted.
    let accepted = match arguments.verb {
        // No baseline is involved: the corpus is compared with itself (AC-5).
        Verb::Cycle => return cycle(&corpus, arguments, &profile).await,
        Verb::Run => baseline(&path)?,
        Verb::Check => {
            committable(&corpus)?;
            Some(baseline(&path)?.ok_or_else(|| {
                Error::Config(format!("there is no baseline at {}", path.display()))
            })?)
        }
        Verb::Baseline { .. } => {
            committable(&corpus)?;
            None
        }
    };
    let measured = run(&corpus, &arguments.corpus, &profile, provider().await?).await?;
    let within = measured.latency.within_budget();
    if !within {
        eprintln!(
            "the run took {:?}, over its budget of {:?}",
            measured.latency.elapsed, measured.latency.budget
        );
    }
    if let Verb::Baseline { commit, date } = &arguments.verb {
        // Printed, never written: accepting a baseline is a person's edit.
        print!(
            "{}",
            Baseline::of(&measured.quality, commit, date).to_toml()
        );
        return Ok(within);
    }

    let mut report = measured.quality.to_toml();
    let mut passed = within;
    if let Some(accepted) = accepted {
        match Comparison::of(&accepted, &measured.quality) {
            Ok(comparison) => {
                report.push_str(&comparison.to_toml());
                if arguments.verb == Verb::Check {
                    passed &= comparison.passed();
                    for (metric, delta) in &comparison.regressions {
                        eprintln!("regression: {metric} {:?} -> {:?}", delta.was, delta.now);
                    }
                }
            }
            Err(error) if arguments.verb == Verb::Check => return Err(error),
            // `run` only reports, so a stale baseline does not stop it.
            Err(error) => eprintln!("not compared: {error}"),
        }
    }
    let out = arguments.out.join(&profile.name);
    create(&out)?;
    write(&out.join("quality.toml"), &report)?;
    write(&out.join("latency.toml"), &measured.latency.to_toml())?;
    println!("reports are in {}", out.display());
    Ok(passed)
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let arguments = match parse(&raw) {
        Ok(arguments) => arguments,
        Err(reason) => {
            eprintln!("{reason}\n{USAGE}");
            return ExitCode::from(3);
        }
    };
    let outcome = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::Io(format!("no runtime: {error}")))
        .and_then(|runtime| runtime.block_on(execute(&arguments)));
    match outcome {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            eprintln!("aicortex-eval: {error}");
            ExitCode::from(3)
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn the_command_line_is_read() {
        let parsed = parse(&words("check --corpus golden --root e")).unwrap();
        assert_eq!(parsed.verb, Verb::Check);
        assert_eq!(parsed.config, "default");
        assert_eq!(parsed.root, PathBuf::from("e"));
        assert_eq!(parsed.out, PathBuf::from("target/eval"));
        let parsed = parse(&words(
            "baseline --corpus golden --commit abc --date 2026-12-22",
        ))
        .unwrap();
        assert!(matches!(parsed.verb, Verb::Baseline { .. }));
    }

    #[test]
    fn a_wrong_command_line_is_refused() {
        for line in [
            "",
            "walk --corpus golden",
            "run",
            "run --corpus",
            "run --corpus ../golden",
            "run --corpus golden --corpus golden",
            "run --corpus golden --commit abc",
            "baseline --corpus golden",
        ] {
            assert!(parse(&words(line)).is_err(), "{line:?}");
        }
    }
}
