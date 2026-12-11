//! **Test 5 — no network call can happen inside the transaction, and it is
//! structural.**
//!
//! The other tests observe behaviour. This one observes *shape*, because the
//! property it defends is not a behaviour that can be triggered — it is the
//! absence of a capability. `mutation` and `outbox` are handed a database
//! transaction and nothing else: no HTTP client, no edge URL, no token, and
//! no import that could produce one. A future edit that added the "while
//! we're here, let's just invalidate" call would have to widen a signature or
//! add an import first, and this test fails on either.
//!
//! It is a grep, and it says so. What makes it worth having is that it is a
//! grep the build runs, in the place where the invariant lives, with the
//! reason attached — rather than a sentence in a README that a future change
//! will contradict silently.
//!
//! Needs nothing: no Postgres, no network, no edge. It runs on every
//! `cargo test --workspace`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Source files under `src/`, as `(relative path, source text)`.
fn sources() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    collect(&root, &root, &mut found);
    assert!(
        found.len() >= 8,
        "expected the whole module map to be scanned, found {:?}",
        found.iter().map(|(name, _)| name).collect::<Vec<_>>()
    );
    found
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in fs::read_dir(dir).expect("read src/") {
        let path: PathBuf = entry.expect("dir entry").path();
        if path.is_dir() {
            collect(root, &path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let name = path
                .strip_prefix(root)
                .expect("under src/")
                .to_string_lossy()
                .into_owned();
            out.push((name, fs::read_to_string(&path).expect("read source")));
        }
    }
}

/// The crate's own code: `//` comments removed, and the trailing
/// `#[cfg(test)]` module dropped.
///
/// Comments go because *documenting* the seam must not look like *crossing*
/// it — `mutation.rs`'s docs necessarily name `reqwest` to explain what it
/// cannot do. Unit-test modules go because their fixtures are data, not
/// convention: a test may legitimately write the literal `"article:2"` to
/// check a codec.
///
/// Deliberately naive — it would mishandle a `//` inside a string literal —
/// which is why the scanner refuses to run on a file containing a block
/// comment rather than pretending to understand one.
fn code_only(source: &str) -> String {
    assert!(
        !source.contains(concat!("/", "*")),
        "this scanner does not understand block comments; the crate does not use them"
    );
    let source = match source.find("#[cfg(test)]") {
        Some(at) => &source[..at],
        None => source,
    };
    source
        .lines()
        .map(|line| match line.find("//") {
            Some(at) => &line[..at],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Anything that could open a socket, spelled the ways it could be spelled.
const NETWORK_TOKENS: &[&str] = &[
    "reqwest",
    "hyper",
    "TcpStream",
    "TcpListener",
    "UdpSocket",
    "std::net",
    "tokio::net",
];

/// The crate's own delivery entry points. Calling one of them reaches the
/// network without naming any HTTP machinery, so the transaction side of
/// the seam may not mention them either.
const DELIVERY_TOKENS: &[&str] = &["relay", "deliver_intent", "RelayConfig"];

/// The transaction side of the seam.
const TRANSACTIONAL_MODULES: &[&str] = &["mutation.rs", "outbox.rs"];

#[test]
fn the_transactional_modules_cannot_reach_the_network() {
    for (name, source) in sources() {
        if !TRANSACTIONAL_MODULES.contains(&name.as_str()) {
            continue;
        }
        let code = code_only(&source);
        for token in NETWORK_TOKENS.iter().chain(DELIVERY_TOKENS) {
            assert!(
                !code.contains(token),
                "src/{name} mentions {token:?} in code.\n\
                 This module runs inside the caller's database transaction. \
                 Holding a transaction open across a network round trip to \
                 the edge is the failure this example exists to make \
                 impossible by construction — delivery belongs in \
                 src/relay.rs, from the row this module wrote."
            );
        }
    }
}

/// The handler owns the transaction, so the seam has to hold there too:
/// nothing between `begin()` and `commit()` may reach the network or the
/// relay, and the relay is woken only after the commit.
#[test]
fn the_handler_holds_no_network_or_delivery_call_inside_its_transaction() {
    let (_, source) = sources()
        .into_iter()
        .find(|(name, _)| name == "web.rs")
        .expect("src/web.rs exists");
    let code = code_only(&source);
    let start = code
        .find(".begin()")
        .expect("the mutation handler opens a transaction");
    let end = start + code[start..].find(".commit()").expect("and commits it");
    let span = &code[start..end];
    for token in NETWORK_TOKENS.iter().chain(DELIVERY_TOKENS) {
        assert!(
            !span.contains(token),
            "src/web.rs mentions {token:?} while its transaction is open:\n{span}"
        );
    }
    assert!(
        code[end..].contains(".wake()"),
        "the relay is woken only after the commit"
    );
}

#[test]
fn the_mutation_takes_a_transaction_and_nothing_that_could_deliver() {
    let (_, source) = sources()
        .into_iter()
        .find(|(name, _)| name == "mutation.rs")
        .expect("src/mutation.rs exists");
    let code = code_only(&source);

    let start = code
        .find("pub async fn edit_article(")
        .expect("edit_article is still the entry point");
    let end = start
        + code[start..]
            .find('{')
            .expect("a function body follows the signature");
    let signature = &code[start..end];

    assert!(
        signature.contains("&mut PgTransaction"),
        "edit_article must take the caller's transaction: {signature}"
    );
    for token in NETWORK_TOKENS
        .iter()
        .chain(["Client", "Url", "token", "endpoint"].iter())
    {
        assert!(
            !signature.contains(token),
            "edit_article's signature mentions {token:?}: {signature}\n\
             Widening it to accept anything deliverable is the change that \
             would let a network call move inside the transaction."
        );
    }
}

#[test]
fn only_the_relay_holds_an_http_client() {
    let carriers: BTreeSet<String> = sources()
        .into_iter()
        .filter(|(_, source)| code_only(source).contains("reqwest"))
        .map(|(name, _)| name)
        .collect();

    assert_eq!(
        carriers,
        BTreeSet::from(["relay.rs".to_owned()]),
        "exactly one module in this crate may talk to the edge"
    );
}

/// The other structural promise this crate makes: it builds with no
/// `DATABASE_URL` and no checked-in `.sqlx` metadata, because it never uses
/// SQLx's compile-time query macros.
#[test]
fn no_compile_time_query_macros_anywhere() {
    let mut files = sources();
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut test_files = Vec::new();
    collect(&tests, &tests, &mut test_files);
    // This file is excluded from its own scan: it necessarily contains the
    // very spellings it is looking for.
    test_files.retain(|(name, _)| name != "structure.rs");
    assert!(
        test_files.len() >= 3,
        "the test suite should be scanned too: {:?}",
        test_files.iter().map(|(name, _)| name).collect::<Vec<_>>()
    );
    files.extend(test_files);

    for (name, source) in files {
        let code = code_only(&source);
        for macro_name in ["query!", "query_as!", "query_scalar!", "query_file"] {
            assert!(
                !code.contains(macro_name),
                "{name} uses sqlx::{macro_name} — a compile-time checked query. \
                 This crate uses runtime-checked sqlx::query/query_as so the \
                 workspace builds with no DATABASE_URL and no .sqlx directory."
            );
        }
    }
}

/// Group names are built in one place. A `format!("article:…")` anywhere else
/// is the beginning of a second naming convention.
#[test]
fn group_names_are_built_only_in_the_groups_module() {
    for (name, source) in sources() {
        if name == "groups.rs" {
            continue;
        }
        let code = code_only(&source);
        assert!(
            !code.contains("\"article:"),
            "src/{name} writes a group name by hand. Group names come from \
             `groups::ArticleId` / `groups::ArticleIndex` so that there is \
             one place the convention lives."
        );
        assert!(
            !code.contains("\"articles:index\""),
            "src/{name} writes the index group name by hand; use \
             `groups::ArticleIndex`."
        );
    }
}
