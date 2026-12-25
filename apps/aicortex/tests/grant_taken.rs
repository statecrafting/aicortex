//! A cell whose grant something else took does not start (011 D-7, 065 D-16).
//!
//! Alone in this file, because a process gives the grant out once. Where the
//! real `serve` runs, it runs in a child process that takes the grant first.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::net::TcpListener;
use std::process::Command;

use aicortex::Aicortex;
use aicortex_store::OpenerGrant;
use aicortex_types::PromotionGrant;

#[test]
fn d16_a_grant_taken_before_the_composition_fails_the_boot() {
    let _taken = OpenerGrant::take().unwrap();
    for _ in 0..2 {
        let refused = aicortex::claim_grants().unwrap_err();
        assert!(
            refused.message().starts_with("opener_grant_taken"),
            "{refused}"
        );
    }
}

/// Which test, and which variables, make this file its own child process.
const CHILD: &str = "d16_child_takes_the_grant_and_serves";
const VERBS: &str = "GRANT_TAKEN_VERBS";
const TAKEN: &str = "GRANT_TAKEN";

/// The child: with the grant already taken, it runs the verbs it is given.
/// Without them, in an ordinary run of the tests, it does nothing.
#[test]
fn d16_child_takes_the_grant_and_serves() {
    let Ok(verbs) = std::env::var(VERBS) else {
        return;
    };
    match std::env::var(TAKEN).unwrap().as_str() {
        "opener" => drop(OpenerGrant::take().unwrap()),
        _ => drop(PromotionGrant::take().unwrap()),
    }
    for verb in verbs.split(',') {
        let code = rahi_cli::run_with::<Aicortex>(&[verb.to_owned()], &rahi_cli::process_env());
        println!("{verb} ended with {code}");
    }
}

/// The real `serve` stops on the refusal before it listens, so the router it
/// had composed never answers. This test holds the port: a `serve` that got as
/// far as listening would say that it could not.
#[test]
fn d16_a_refused_cell_never_listens() {
    refuses("opener", "opener_grant_taken");
}

/// 011 D-7: the same for the grant to promote.
#[test]
fn d7_011_a_cell_without_the_promotion_grant_never_listens() {
    refuses("promotion", "promotion_grant_taken");
}

fn refuses(taken: &str, code: &str) {
    for _ in 0..5 {
        let free = || TcpListener::bind("127.0.0.1:0").unwrap();
        let data = tempfile::tempdir().unwrap();
        let (held, api, raft) = (free(), free(), free());
        let address = |listener: &TcpListener| listener.local_addr().unwrap().to_string();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([CHILD, "--exact", "--nocapture"])
            .env_clear()
            .env(VERBS, "first-boot,migrate,serve")
            .env(TAKEN, taken)
            .env("RAHI_PUBLIC_URL", format!("http://{}", address(&held)))
            .env("RAHI_LISTEN_ADDR", address(&held))
            .env("RAHI_DATA_DIR", data.path())
            .env("RAHI_HIQLITE_API_ADDR", address(&api))
            .env("RAHI_HIQLITE_RAFT_ADDR", address(&raft))
            .env("RAHI_RAUTHY_MODE", "none");
        drop((api, raft));
        let output = child.output().unwrap();
        let out = String::from_utf8_lossy(&output.stdout);
        let err = String::from_utf8_lossy(&output.stderr);
        // Another process can take a released port in between; start over then.
        if !out.contains("migrate ended with 0") {
            assert!(err.contains("Address already in use"), "{out}\n{err}");
            continue;
        }
        if !err.contains("cannot listen on") && err.contains("Address already in use") {
            continue;
        }
        assert!(err.contains(code), "{out}\n{err}");
        assert!(!err.contains("cannot listen on"), "{out}\n{err}");
        assert!(!out.contains("serve ended with 0"), "{out}\n{err}");
        return;
    }
    panic!("no deployment could be prepared")
}
