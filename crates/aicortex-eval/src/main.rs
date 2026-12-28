//! `aicortex-eval`: run the corpus, check it against the baseline, print a new
//! baseline, or measure recall over a curation cycle (spec 040 B-4, B-5, AC-5);
//! run a preregistered confirmation on a sealed set (B-10); measure recall on a
//! public benchmark (B-9); and count contradictions among results (B-12).
//!
//! The embedding model is configured by the same `AICORTEX_EMBED_*` variables
//! as the server, and must be the local provider: nothing here downloads
//! anything, and only `contradictions` calls out. Exit codes are 0 for a pass, 1 for a regression or an
//! overrun time budget, and 3 when nothing could be measured.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use aicortex_embed::{EmbeddingConfig, EmbeddingProvider, NoTransport};
use aicortex_eval::contradictions::{self, Probe};
use aicortex_eval::external::{self, Suite};
use aicortex_eval::judge::MessagesApi;
use aicortex_eval::prereg::{self, SealedSet, Verdict};
use aicortex_eval::report::{Baseline, Comparison};
use aicortex_eval::runner::{Profile, run};
use aicortex_eval::{Corpus, JudgeKind, curation};
use rahi_kernel::Manifest;
use rahi_types::{Error, Sub};

const USAGE: &str = "\
usage: aicortex-eval run      --corpus <name> [options]
       aicortex-eval check    --corpus <name> [options]
       aicortex-eval cycle    --corpus <name> [options]
       aicortex-eval baseline --corpus <name> --commit <id> --date <YYYY-MM-DD> [options]
       aicortex-eval seal     --data <dir>
       aicortex-eval confirm  <prereg> --data <dir> --date <YYYY-MM-DD>
                              [--root <dir>] [--branch <ref>]
       aicortex-eval external --suite <name> --data <file> [options]
       aicortex-eval contradictions --corpus <name> --sample <n> --host <host>
                              --model <id> [--k <n>] [--port <n>] [options]

`seal` prints the digest of a set. `confirm` runs a sealed set once, for the
preregistration <root>/prereg/<prereg>.toml, and appends the outcome to it.
It exits 0 for a pass and 1 for a fail or an inconclusive result.
`external` runs a file of the suite <root>/external/<name>/suite.toml, which must
have a digest pinned there, and writes external-<name>.toml.
`contradictions` asks the judge <id> at <host> about every pair among the first
<k> results (default 5) of <n> queries, one call for each pair, and writes
contradictions.toml. <root>/judge/manifest.toml must name the host; as it ships
it names none. AICORTEX_JUDGE_KEY is the judge's API key. --port is for a judge
on this machine, at 127.0.0.1.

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
    Contradictions(Asking),
}

/// What the contradiction probe is told (B-12).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Asking {
    sample: usize,
    k: usize,
    host: String,
    model: String,
    port: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Arguments {
    verb: Verb,
    corpus: String,
    config: String,
    root: PathBuf,
    out: PathBuf,
}

/// The commands that run data from outside the repository, and take no corpus.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Supplied {
    External {
        suite: String,
        data: PathBuf,
        config: String,
        root: PathBuf,
        out: PathBuf,
    },
    Seal {
        data: PathBuf,
    },
    Confirm {
        prereg: String,
        data: PathBuf,
        date: String,
        root: PathBuf,
        branch: String,
    },
}

/// `None` when the command is not one of [`Supplied`].
fn parse_supplied(arguments: &[String]) -> Result<Option<Supplied>, String> {
    if let [verb, rest @ ..] = arguments
        && verb == "external"
    {
        let mut flags = flags(rest)?;
        let suite = flags.remove("--suite").ok_or("--suite is needed")?;
        let parsed = Supplied::External {
            suite: name("--suite", suite)?,
            data: PathBuf::from(flags.remove("--data").ok_or("--data is needed")?),
            config: name("--config", flags.remove("--config").unwrap_or("default"))?,
            root: PathBuf::from(flags.remove("--root").unwrap_or("eval")),
            out: PathBuf::from(flags.remove("--out").unwrap_or("target/eval")),
        };
        return match flags.keys().next() {
            Some(flag) => Err(format!("unknown option {flag}")),
            None => Ok(Some(parsed)),
        };
    }
    let (prereg, rest) = match arguments {
        [verb, rest @ ..] if verb == "seal" => (None, rest),
        [verb, prereg, rest @ ..] if verb == "confirm" => (Some(prereg), rest),
        [verb] if verb == "confirm" => return Err("confirm needs a preregistration".to_owned()),
        _ => return Ok(None),
    };
    // First, so that a forgotten name is what the answer is about.
    let prereg = prereg
        .map(|prereg| name("the preregistration", prereg))
        .transpose()?;
    let mut flags = flags(rest)?;
    let data = PathBuf::from(flags.remove("--data").ok_or("--data is needed")?);
    let parsed = match prereg {
        None => Supplied::Seal { data },
        Some(prereg) => Supplied::Confirm {
            prereg,
            data,
            date: date(flags.remove("--date").ok_or("--date is needed")?)?,
            root: PathBuf::from(flags.remove("--root").unwrap_or("eval")),
            branch: flags
                .remove("--branch")
                .unwrap_or(prereg::DEFAULT_BRANCH)
                .to_owned(),
        },
    };
    match flags.keys().next() {
        Some(flag) => Err(format!("unknown option {flag}")),
        None => Ok(Some(parsed)),
    }
}

fn flags(rest: &[String]) -> Result<BTreeMap<&str, &str>, String> {
    let mut flags = BTreeMap::new();
    let mut rest = rest.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or(format!("{flag} has no value"))?;
        if flags.insert(flag.as_str(), value.as_str()).is_some() {
            return Err(format!("{flag} is given twice"));
        }
    }
    Ok(flags)
}

fn number<N: std::str::FromStr>(flag: &str, value: &str) -> Result<N, String> {
    value.parse().map_err(|_| format!("{flag} is a number"))
}

/// A name that is safe as one path component.
fn name(flag: &str, value: &str) -> Result<String, String> {
    let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    if value.is_empty() || value.starts_with('-') || !value.bytes().all(plain) {
        return Err(format!(
            "{flag} is lowercase letters, digits and hyphens, and starts with no hyphen"
        ));
    }
    Ok(value.to_owned())
}

/// A day of the calendar. It goes into a record that is kept.
fn date(value: &str) -> Result<String, String> {
    let parts: Vec<&str> = value.split('-').collect();
    let number = |part: &str, width: usize| {
        (part.len() == width && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse::<u32>().ok())
            .flatten()
    };
    let known = if let [year, month, day] = parts.as_slice() {
        number(year, 4)
            .zip(number(month, 2))
            .zip(number(day, 2))
            .is_some_and(|((year, month), day)| {
                let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100))
                    || year.is_multiple_of(400);
                let days = match month {
                    2 if leap => 29,
                    2 => 28,
                    4 | 6 | 9 | 11 => 30,
                    1..=12 => 31,
                    _ => 0,
                };
                (1..=days).contains(&day)
            })
    } else {
        false
    };
    if known {
        Ok(value.to_owned())
    } else {
        Err("--date is a day, as in 2027-01-31".to_owned())
    }
}

fn parse(arguments: &[String]) -> Result<Arguments, String> {
    let (verb, rest) = arguments.split_first().ok_or("no command")?;
    let mut flags = flags(rest)?;
    let verb = match verb.as_str() {
        "run" => Verb::Run,
        "check" => Verb::Check,
        "cycle" => Verb::Cycle,
        "baseline" => Verb::Baseline {
            commit: flags
                .remove("--commit")
                .ok_or("--commit is needed")?
                .to_owned(),
            date: date(flags.remove("--date").ok_or("--date is needed")?)?,
        },
        "contradictions" => {
            let mut needed = |flag| flags.remove(flag).ok_or(format!("{flag} is needed"));
            let asking = Asking {
                sample: number("--sample", needed("--sample")?)?,
                host: needed("--host")?.to_owned(),
                model: needed("--model")?.to_owned(),
                k: number("--k", flags.remove("--k").unwrap_or("5"))?,
                port: flags
                    .remove("--port")
                    .map(|port| number("--port", port))
                    .transpose()?,
            };
            Verb::Contradictions(asking)
        }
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

/// Count contradictions among results (B-12). The rate is no gate, so a finished
/// probe is a pass.
async fn contradictions(
    corpus: &Corpus,
    arguments: &Arguments,
    asking: &Asking,
    profile: &Profile,
) -> Result<bool, Error> {
    let path = arguments.root.join("judge").join("manifest.toml");
    let ceiling = std::fs::read_to_string(&path)
        .map_err(|error| Error::Io(format!("cannot read {}: {error}", path.display())))?;
    let probe = Probe {
        sample: asking.sample,
        k: asking.k,
        ceiling: Manifest::parse(&ceiling)?,
        host: asking.host.clone(),
    };
    let key = std::env::var("AICORTEX_JUDGE_KEY")
        .map_err(|_| Error::Config("AICORTEX_JUDGE_KEY is not set".to_owned()))?;
    let judge = MessagesApi::new(&asking.model, &key, asking.port)?;
    let found = contradictions::run(corpus, profile, provider().await?, &probe, &judge).await?;
    let out = arguments.out.join(&profile.name);
    create(&out)?;
    let path = out.join("contradictions.toml");
    write(
        &path,
        &found.to_toml(&arguments.corpus, &profile.name, &probe),
    )?;
    println!("the report is in {}", path.display());
    Ok(true)
}

/// Do what was asked of data from outside the repository (B-9, B-10).
async fn supplied(asked: &Supplied) -> Result<bool, Error> {
    let (prereg, data, date, root, branch) = match asked {
        Supplied::External {
            suite,
            data,
            config,
            root,
            out,
        } => return external(suite, data, config, root, out).await,
        Supplied::Seal { data } => {
            println!("{}", SealedSet::load(data)?.digest);
            return Ok(true);
        }
        Supplied::Confirm {
            prereg,
            data,
            date,
            root,
            branch,
        } => (prereg, data, date, root, branch),
    };
    // Everything that can refuse does so before the set is run.
    let (registered, standing) = prereg::registered(root, branch, prereg)?;
    let set = SealedSet::load(data)?;
    registered.admits(&set)?;
    let profiles = [
        registered.baseline().profile("baseline")?,
        registered.candidate().profile("candidate")?,
    ];
    let mut measured = Vec::new();
    for profile in &profiles {
        measured.push(run(&set.corpus, prereg, profile, provider().await?).await?);
    }
    let [baseline, candidate] = measured.as_slice() else {
        return Err(Error::Integrity("two configurations are compared".into()));
    };
    let outcome = registered.judge(&baseline.quality, &candidate.quality)?;
    let record = outcome.to_toml(date, &standing);
    // Written before it is shown, so that no result is seen and not recorded.
    prereg::append(root, prereg, &record)?;
    println!("{record}\ncommit this to {branch}, whatever it says: it is the record of the run");
    Ok(outcome.verdict == Verdict::Pass)
}

/// Measure recall on a file of a public benchmark (B-9).
async fn external(
    suite: &str,
    data: &Path,
    config: &str,
    root: &Path,
    out: &Path,
) -> Result<bool, Error> {
    let profile = Profile::named(config)
        .ok_or_else(|| Error::Config(format!("no profile named {config}")))?;
    let suite = Suite::load(root, suite)?;
    let bytes = std::fs::read(data)
        .map_err(|error| Error::Io(format!("cannot read {}: {error}", data.display())))?;
    let dataset = suite.admit(&bytes)?;
    drop(bytes);
    let commit = prereg::checked_out(root)?;
    let measured = external::run(&suite, &dataset, &profile, provider().await?).await?;
    create(out)?;
    let path = out.join(format!("external-{}.toml", suite.name));
    write(&path, &measured.to_toml(&commit))?;
    println!("the report is in {}", path.display());
    Ok(true)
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
    let accepted = match &arguments.verb {
        // No baseline is involved: the corpus is compared with itself (AC-5).
        Verb::Cycle => return cycle(&corpus, arguments, &profile).await,
        Verb::Contradictions(asking) => {
            return contradictions(&corpus, arguments, asking, &profile).await;
        }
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

enum Asked {
    Supplied(Supplied),
    Corpus(Arguments),
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let asked = parse_supplied(&raw).and_then(|supplied| match supplied {
        Some(supplied) => Ok(Asked::Supplied(supplied)),
        None => parse(&raw).map(Asked::Corpus),
    });
    let asked = match asked {
        Ok(asked) => asked,
        Err(reason) => {
            eprintln!("{reason}\n{USAGE}");
            return ExitCode::from(3);
        }
    };
    let outcome = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::Io(format!("no runtime: {error}")))
        .and_then(|runtime| {
            runtime.block_on(async {
                match &asked {
                    Asked::Supplied(asked) => supplied(asked).await,
                    Asked::Corpus(arguments) => execute(arguments).await,
                }
            })
        });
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
    fn b10_the_commands_of_a_sealed_set_are_read() {
        let parsed = parse_supplied(&words("confirm less-text --data /set --date 2027-01-02"));
        let Some(Supplied::Confirm {
            prereg,
            branch,
            root,
            ..
        }) = parsed.unwrap()
        else {
            unreachable!("it is a confirmation");
        };
        assert_eq!(
            (prereg.as_str(), branch.as_str()),
            ("less-text", "origin/main")
        );
        assert_eq!(root, PathBuf::from("eval"));
        assert!(
            parse_supplied(&words("seal --data /set"))
                .unwrap()
                .is_some()
        );
        assert!(
            parse_supplied(&words("run --corpus team"))
                .unwrap()
                .is_none()
        );
        for line in [
            "seal",
            "seal --data /set --date 2027-01-02",
            "confirm",
            "confirm less-text",
            "confirm less-text --data /set",
            "confirm ../less-text --data /set --date 2027-01-02",
            "confirm --data /set --date 2027-01-02",
        ] {
            assert!(parse_supplied(&words(line)).is_err(), "{line:?}");
        }
        let forgotten = parse_supplied(&words("confirm --data /set --date 2027-01-02"));
        assert!(forgotten.unwrap_err().starts_with("the preregistration is"));
    }

    #[test]
    fn b9_the_command_of_a_benchmark_is_read() {
        let parsed = parse_supplied(&words("external --suite miniature --data d.json"));
        let Some(Supplied::External { suite, config, .. }) = parsed.unwrap() else {
            unreachable!("it is a benchmark");
        };
        assert_eq!((suite.as_str(), config.as_str()), ("miniature", "default"));
        for line in [
            "external",
            "external --suite miniature",
            "external --data d.json",
            "external --suite ../miniature --data d.json",
            "external --suite miniature --data d.json --corpus team",
        ] {
            assert!(parse_supplied(&words(line)).is_err(), "{line:?}");
        }
    }

    #[test]
    fn a_date_is_a_day_of_the_calendar() {
        for day in ["2027-01-31", "2028-02-29", "2000-02-29", "2027-12-01"] {
            assert_eq!(date(day).as_deref(), Ok(day));
        }
        for day in [
            "",
            "D",
            "2027-1-31",
            "2027-01-32",
            "2027-01-00",
            "2027-13-01",
            "2027-00-01",
            "2027-04-31",
            "2027-02-29",
            "2100-02-29",
            "31-01-2027",
            "2027-01-31T10",
            "2027-01-+1",
            "2027-01-31-1",
        ] {
            assert!(date(day).is_err(), "{day:?}");
            let line = format!("confirm less-text --data /set --date {day}");
            assert!(parse_supplied(&words(&line)).is_err(), "{day:?}");
            let line = format!("baseline --corpus golden --commit abc --date {day}");
            assert!(parse(&words(&line)).is_err(), "{day:?}");
        }
    }

    #[test]
    fn b12_the_command_of_the_probe_is_read() {
        let line = "contradictions --corpus team --sample 20 --host judge.example --model m";
        let Verb::Contradictions(asking) = parse(&words(line)).unwrap().verb else {
            unreachable!("it is a probe");
        };
        assert_eq!((asking.sample, asking.k, asking.port), (20, 5, None));
        for line in [
            "contradictions --corpus team --sample 20 --model m",
            "contradictions --corpus team --sample 20 --host judge.example",
            "contradictions --corpus team --host judge.example --model m",
            "contradictions --corpus team --sample all --host judge.example --model m",
            "contradictions --corpus team --sample 2 --host 127.0.0.1 --model m --port 99999",
        ] {
            assert!(parse(&words(line)).is_err(), "{line:?}");
        }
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
