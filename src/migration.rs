//! One-time migration of the config graph out of the combined store (contreforts-workspace#58,
//! D8 part 2a). See `tests/migration.rs` for the behaviour this module is pinned against, and
//! that file's own extensive doc comments for the full rationale -- summarised here only where
//! it bears on an implementation choice.
//!
//! # Why the already-populated check is scoped to `CONFIG_GRAPH`, not whole-store emptiness
//!
//! D6's reserved-product-graph reload ([`crate::ConfigStore::reload_product_graph`]) runs at
//! every process startup and writes into this same physical store, under
//! [`crate::PRODUCT_GRAPH`] -- a *different* named graph from `CONFIG_GRAPH`. Ordering between
//! that reload and this migration is part 2b's to wire; a naive "is the whole store non-empty?"
//! check would see the product-graph reload's own triples (if it ran first) and conclude
//! migration had already happened -- forever, silently, on every future startup, without ever
//! copying the real, hand-entered configuration this feature exists to preserve. Scoping the
//! check to `CONFIG_GRAPH` content specifically makes this correct regardless of which runs
//! first: startup ordering becomes belt-and-braces, never load-bearing.
//!
//! # Why "both stores hold a config graph" is not itself logged as a warning
//!
//! This migration copies and deliberately does not delete -- the source is the only rollback
//! that exists for data nothing can regenerate. That means after the *first* successful
//! migration, both the combined store and the config store permanently hold a config graph:
//! that is the normal steady state, not an anomaly. A warning that fires on this state would
//! fire on every subsequent startup forever, and a warning everyone learns to ignore is worse
//! than silence -- it would devalue the loud, one-time logging the real migration path below
//! genuinely needs. So [`MigrationOutcome::ConfigStoreAlreadyPopulated`] is a plain no-op: no
//! `tracing` event at all on this path. Do not "fix" this into a warning.
#[cfg(feature = "legacy-combined-store-migration")]
use std::path::Path;

use oxigraph::model::{GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term};
use oxigraph::store::Store;
use tracing::info;

use contreforts_core::namespaces::{CONFIG_GRAPH, DATA_NS, RDF};

use crate::{ConfigStore, ConfigStoreError};

/// What [`migrate_config_graph_if_needed`] did, named rather than a bare `bool` so a caller (and
/// this crate's own tests) can tell "migrated N triples" apart from the two distinct reasons
/// nothing happened -- nothing here is silent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationOutcome {
    /// A real, one-time copy happened: `triples_copied` `CONFIG_GRAPH` triples were copied from
    /// the combined store into the config store, and independently verified present there
    /// afterwards.
    Migrated { triples_copied: usize },
    /// The config store already held `CONFIG_GRAPH` content before this call -- nothing was
    /// copied. See this module's top doc comment for why this is the normal steady state, not
    /// logged as a warning.
    ConfigStoreAlreadyPopulated,
    /// There was nothing to migrate: no store exists at `combined_store_path` at all, or one
    /// exists but holds no `CONFIG_GRAPH` content.
    NothingToMigrate,
}

/// Migrate `CONFIG_GRAPH` out of the combined store at `combined_store_path`, into
/// `config_store`, exactly once.
///
/// Meant to be called at every process startup (part 2b's wiring), before any consumer touches
/// `config_store` -- but correct regardless of what else has already run against `config_store`
/// first, because the already-populated check below is scoped to `CONFIG_GRAPH` content
/// specifically (see this module's top doc comment). Startup ordering relative to D6's
/// product-graph reload is therefore belt-and-braces, never load-bearing.
///
/// # What this does, in order
///
/// 1. If `config_store` already holds any `CONFIG_GRAPH` triple, this is a no-op --
///    [`MigrationOutcome::ConfigStoreAlreadyPopulated`], nothing logged (see top doc comment).
/// 2. If nothing exists at `combined_store_path`, this is a no-op, and does **not** create
///    anything there (unlike `Store::open`, which would silently create a store at any path
///    handed to it) -- [`MigrationOutcome::NothingToMigrate`].
/// 3. Otherwise the combined store is opened just long enough to read its `CONFIG_GRAPH` quads,
///    then the handle is dropped immediately. Copy, never move: nothing is ever written back to
///    the combined store, which stays the only rollback for data nothing can regenerate.
///    Dropping the handle here (rather than holding it) is also what makes step 5's reopen of
///    the same path legal -- Oxigraph's on-disk backend cannot hold two live handles on one path
///    in one process.
/// 4. If the combined store holds no `CONFIG_GRAPH` triples, this is a no-op --
///    [`MigrationOutcome::NothingToMigrate`].
/// 5. Otherwise the quads read in step 3 are written into `config_store`, the combined store is
///    reopened fresh, and [`verify_config_graph_copy`] checks the copy against what is actually
///    on disk -- not trusting the copy step's own correctness. An incomplete copy is a named
///    error ([`ConfigStoreError::ConfigGraphCopyIncomplete`]), never a warning, never a partial
///    success. Only once verification passes is this logged at `info`, naming both paths and the
///    triple count -- the one path that genuinely needs to be loud -- and
///    [`MigrationOutcome::Migrated`] returned.
///
/// # Errors
///
/// - [`ConfigStoreError::Open`] if a store exists at `combined_store_path` but cannot be opened.
/// - [`ConfigStoreError::Storage`] if reading or writing quads fails.
/// - [`ConfigStoreError::ConfigGraphCopyIncomplete`] if verification finds the copy incomplete.
///
/// Gated behind the `legacy-combined-store-migration` Cargo feature (off by default): reading
/// `combined_store_path` needs oxigraph's RocksDB backend, which this crate otherwise no longer
/// links (see `crate::persistence`'s module doc).
#[cfg(feature = "legacy-combined-store-migration")]
pub fn migrate_config_graph_if_needed(
    combined_store_path: impl AsRef<Path>,
    config_store: &ConfigStore,
) -> Result<MigrationOutcome, ConfigStoreError> {
    let combined_store_path = combined_store_path.as_ref();

    if config_graph_is_populated(config_store.inner())? {
        return Ok(MigrationOutcome::ConfigStoreAlreadyPopulated);
    }

    if !combined_store_path.exists() {
        return Ok(MigrationOutcome::NothingToMigrate);
    }

    let source_quads = {
        let source = open_store(combined_store_path)?;
        let quads = config_graph_quads(&source)?;
        // Release this handle before this function reopens the same path below for
        // verification -- the on-disk backend cannot hold two live handles on one path in one
        // process.
        drop(source);
        quads
    };

    if source_quads.is_empty() {
        return Ok(MigrationOutcome::NothingToMigrate);
    }

    config_store.inner().extend(source_quads)?;

    let reopened_source = open_store(combined_store_path)?;
    let triples_copied = verify_config_graph_copy(&reopened_source, config_store)?;
    drop(reopened_source);

    info!(
        combined_store_path = %combined_store_path.display(),
        config_store_path = %config_store
            .path()
            .map(|p| p.display().to_string())
            // ConfigStore::open (this struct's only constructor since contreforts-workspace#58
            // D8 part 2b deleted the from_arc bridge) always records a path -- this fallback is
            // defensive, not reachable in practice.
            .unwrap_or_else(|| "<unknown ConfigStore path>".to_string()),
        triples_copied,
        "config-graph migration: copied and verified {triples_copied} triple(s) from the \
         combined store at {} into the config store -- the combined store's own copy is left \
         untouched",
        combined_store_path.display(),
    );

    Ok(MigrationOutcome::Migrated { triples_copied })
}

/// Migrate every graph a *pre-existing*, **RocksDB-backed** config-store datadir holds -- the
/// format [`ConfigStore::open`] itself used before contreforts-config#22 replaced it with the
/// per-graph Turtle-file persistence in [`crate::persistence`] -- into that new format, at the
/// same path, exactly once.
///
/// Distinct from [`migrate_config_graph_if_needed`] above: that migration copies `CONFIG_GRAPH`
/// out of contreforts-kg's *combined* store, a different physical store this crate never wrote
/// to itself. This one recovers a `ConfigStore`'s **own** prior on-disk format at its own path --
/// the far more common case, since every real `ConfigStore` deployment that existed before this
/// crate dropped RocksDB has one, whether or not it ever also ran the combined-store migration.
/// Without this, the moment a binary upgrades, that data does not error and does not merge -- it
/// simply never loads, because [`ConfigStore::open`]'s `Store::new()` starts empty and no
/// `config_graph.ttl` exists yet at that path. This crate's recurring rule
/// (contreforts-workspace#18) applies here exactly as it does everywhere else: configuration is
/// hand-entered and not re-derivable, so this must never be a silent, undetected data loss.
///
/// # What this does, in order
///
/// 1. If `config_store` already holds any `CONFIG_GRAPH` triple (real Turtle-file content, since
///    this must always be called *after* [`ConfigStore::open`]'s own load has already happened),
///    this is a no-op -- [`MigrationOutcome::ConfigStoreAlreadyPopulated`]. A fresh `open` cannot
///    otherwise tell "empty legacy RocksDB store" apart from "never configured", so this check is
///    what makes this migration idempotent.
/// 2. If `config_store.path()` names no directory, or that directory holds no RocksDB `CURRENT`
///    file -- oxigraph's own on-disk backend's marker of a real RocksDB database, and a plain,
///    dependency-free way to test for one without paying to open it first -- this is
///    [`MigrationOutcome::NothingToMigrate`]: no such legacy store exists at this path.
/// 3. Otherwise the RocksDB store at that same path is opened just long enough to copy every
///    quad from [`contreforts_core::namespaces::CONFIG_GRAPH`] and every graph named under
///    [`crate::IMPORTED_ONTOLOGY_GRAPH_PREFIX`] -- **not** every graph the legacy store happens
///    to hold, so a stale [`crate::PRODUCT_GRAPH`] copy (rebuilt from compiled-in Turtle at every
///    startup regardless, via [`crate::ConfigStore::reload_product_graph`]) is never carried
///    forward. The handle is dropped immediately afterward: oxigraph's on-disk backend cannot
///    hold two live handles on one path in one process, and nothing here ever writes back to
///    it -- copy, never move, so the RocksDB files are left on disk as this migration's own
///    rollback, exactly like [`migrate_config_graph_if_needed`]'s.
/// 4. If nothing was found under either graph class, this is
///    [`MigrationOutcome::NothingToMigrate`].
/// 5. Otherwise the copied quads are inserted into `config_store`'s in-memory store and persisted
///    to their new Turtle files, one [`crate::ConfigStore::persist_graph`] call per migrated
///    graph -- so a crash between reading the legacy store and finishing this step leaves either
///    nothing migrated (a rerun is safe: step 1 will not yet see it as populated) or a fully
///    migrated set of Turtle files, never a partially-written one.
/// 6. Logged at `info`, naming the path, the graph count and the total triple count copied -- the
///    one path that genuinely needs to be loud -- and [`MigrationOutcome::Migrated`] returned.
///
/// # Errors
///
/// - [`ConfigStoreError::Open`] if a RocksDB store exists at this path but cannot be opened.
/// - [`ConfigStoreError::Storage`] if reading its quads fails.
/// - Any error [`crate::ConfigStore::persist_graph`] itself returns, if writing a migrated
///   graph's new Turtle file fails.
///
/// Gated behind the `legacy-combined-store-migration` feature, same as
/// [`migrate_config_graph_if_needed`]: reading the legacy RocksDB store needs oxigraph's RocksDB
/// backend, which this crate otherwise no longer links.
#[cfg(feature = "legacy-combined-store-migration")]
pub fn migrate_rocksdb_datadir_if_needed(
    config_store: &ConfigStore,
) -> Result<MigrationOutcome, ConfigStoreError> {
    if config_graph_is_populated(config_store.inner())? {
        return Ok(MigrationOutcome::ConfigStoreAlreadyPopulated);
    }

    let Some(path) = config_store.path() else {
        return Ok(MigrationOutcome::NothingToMigrate);
    };

    if !path.join("CURRENT").is_file() {
        return Ok(MigrationOutcome::NothingToMigrate);
    }

    let quads_by_graph = {
        let legacy_store = open_store(path)?;
        let quads = migratable_quads(&legacy_store)?;
        // Release this handle before config_store.persist_graph (indirectly, via this
        // function's caller reopening the same path elsewhere) could ever need it -- the
        // on-disk backend cannot hold two live handles on one path in one process, the same
        // constraint migrate_config_graph_if_needed's own reopen dance works around above.
        drop(legacy_store);
        quads
    };

    if quads_by_graph.is_empty() {
        return Ok(MigrationOutcome::NothingToMigrate);
    }

    let mut triples_copied = 0;
    for (graph, quads) in &quads_by_graph {
        triples_copied += quads.len();
        config_store.inner().extend(quads.clone())?;
        config_store.persist_graph(graph)?;
    }

    info!(
        path = %path.display(),
        graphs = quads_by_graph.len(),
        triples_copied,
        "config-store migration: recovered and persisted {triples_copied} triple(s) across {} \
         graph(s) from the pre-existing RocksDB-backed store at {} -- its files are left \
         untouched on disk",
        quads_by_graph.len(),
        path.display(),
    );

    Ok(MigrationOutcome::Migrated { triples_copied })
}

/// Every quad in `store` worth carrying into the new per-graph Turtle persistence, grouped by
/// graph: [`contreforts_core::namespaces::CONFIG_GRAPH`] and every graph named under
/// [`crate::IMPORTED_ONTOLOGY_GRAPH_PREFIX`] -- deliberately not every graph the store holds; see
/// [`migrate_rocksdb_datadir_if_needed`]'s doc comment for why [`crate::PRODUCT_GRAPH`] must be
/// excluded. Graphs with no quads are omitted entirely, so an empty legacy store (or one holding
/// only excluded graphs) yields an empty result rather than a set of zero-triple entries.
#[cfg(feature = "legacy-combined-store-migration")]
fn migratable_quads(store: &Store) -> Result<Vec<(NamedNode, Vec<Quad>)>, ConfigStoreError> {
    use crate::IMPORTED_ONTOLOGY_GRAPH_PREFIX;
    use oxigraph::model::NamedOrBlankNode;

    let mut result = Vec::new();
    for graph_name in store.named_graphs() {
        let graph = match graph_name.map_err(ConfigStoreError::Storage)? {
            NamedOrBlankNode::NamedNode(node) => node,
            // A legacy store cannot have written config data into a blank-node-named graph
            // through anything this crate's own engine ever exposed -- skip rather than error,
            // since this migration only ever wants CONFIG_GRAPH and ontology graphs by name.
            NamedOrBlankNode::BlankNode(_) => continue,
        };
        let is_migratable = graph.as_str() == CONFIG_GRAPH
            || graph.as_str().starts_with(IMPORTED_ONTOLOGY_GRAPH_PREFIX);
        if !is_migratable {
            continue;
        }

        let quads: Vec<Quad> = store
            .quads_for_pattern(None, None, None, Some((&graph).into()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(ConfigStoreError::Storage)?;
        if !quads.is_empty() {
            result.push((graph, quads));
        }
    }
    Ok(result)
}

/// Verify that every `CONFIG_GRAPH` triple in `source` is also present in `config_store`'s own
/// `CONFIG_GRAPH`, returning the number found. Exposed separately from
/// [`migrate_config_graph_if_needed`] (which calls this internally, right after copying) so it
/// can be pinned directly against a deliberately incomplete target, rather than trusting the copy
/// step's own correctness.
///
/// # Errors
///
/// [`ConfigStoreError::ConfigGraphCopyIncomplete`] if any of `source`'s `CONFIG_GRAPH` triples is
/// missing from `config_store` -- naming both the source's total triple count and how many were
/// actually found, so an operator can see exactly how incomplete the copy was, not merely that
/// something was wrong.
pub fn verify_config_graph_copy(
    source: &Store,
    config_store: &ConfigStore,
) -> Result<usize, ConfigStoreError> {
    let expected = config_graph_quads(source)?;
    let expected_total = expected.len();

    let target = config_graph_quads(config_store.inner())?;
    let target: std::collections::HashSet<&Quad> = target.iter().collect();

    let found = expected.iter().filter(|q| target.contains(q)).count();

    if found == expected_total {
        Ok(found)
    } else {
        Err(ConfigStoreError::ConfigGraphCopyIncomplete {
            expected: expected_total,
            found,
        })
    }
}

/// Every quad under `CONFIG_GRAPH` in `store`.
fn config_graph_quads(store: &Store) -> Result<Vec<Quad>, ConfigStoreError> {
    let graph = config_graph_name();
    store
        .quads_for_pattern(None, None, None, Some((&graph).into()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(ConfigStoreError::Storage)
}

/// Whether `store` holds any `CONFIG_GRAPH` triple at all -- deliberately not "is the whole
/// store empty" (see this module's top doc comment for why).
#[cfg(feature = "legacy-combined-store-migration")]
fn config_graph_is_populated(store: &Store) -> Result<bool, ConfigStoreError> {
    let graph = config_graph_name();
    match store
        .quads_for_pattern(None, None, None, Some((&graph).into()))
        .next()
    {
        Some(Ok(_)) => Ok(true),
        Some(Err(e)) => Err(ConfigStoreError::Storage(e)),
        None => Ok(false),
    }
}

fn config_graph_name() -> NamedNode {
    NamedNode::new(CONFIG_GRAPH).expect("CONFIG_GRAPH is a valid IRI")
}

/// Open a store at `path`, mapping a failure onto the same [`ConfigStoreError::Open`] shape
/// [`ConfigStore::open`] itself uses. Requires the `legacy-combined-store-migration` feature --
/// see [`migrate_config_graph_if_needed`]'s doc comment.
#[cfg(feature = "legacy-combined-store-migration")]
fn open_store(path: &Path) -> Result<Store, ConfigStoreError> {
    Store::open(path).map_err(|source| ConfigStoreError::Open {
        path: path.to_path_buf(),
        source: std::io::Error::other(source),
    })
}

/// The class every ERPNext instance is typed with, whatever namespace its fields live in
/// (`core:` with no declaration in force, `erpnext:` with one).
const ERPNEXT_TYPE_NAME: &str = "ErpNextConnector";

/// The label an ERPNext instance stored as a singleton moves to: the same `"default"` every
/// label-scoped kind falls back to when it is addressed without a label.
const DEFAULT_LABEL: &str = "default";

/// Move every ERPNext instance stored at the old singleton IRI `connector/erpnext/{slug}` to the
/// label `default`, at `connector/erpnext/{slug}/default`, and return how many moved.
///
/// ERPNext was a singleton connector kind (one instance per company, no `label`) until it became
/// label-scoped: a company may hold several ERPNext instances, each an instance URL plus the API
/// key/secret pair ERPNext sends as `token key:secret`. Without this an instance stored before
/// the change would still be in the graph but out of reach: every reader looks at the
/// three-segment IRI and lists instances by their `label` triple.
///
/// For each such subject: every quad it is the subject of moves to the new IRI, every quad
/// naming it as object (the company's `core:hasConnector` link) is repointed, and it gains a
/// `label "default"` triple in the namespace of its own `rdf:type` (`core:` or `erpnext:`), which
/// is where the typed and declared readers look for it. The config graph is persisted once if
/// anything moved, and the move is logged.
///
/// Idempotent: a graph with nothing at a two-segment ERPNext IRI is left untouched. Called by
/// [`ConfigStore::open`] after loading, so every process start applies it.
///
/// # Errors
///
/// [`ConfigStoreError::LegacyErpNextLabelTaken`] when `connector/erpnext/{slug}/default` already
/// holds an instance. Nothing is changed for any company in that case.
pub fn relabel_singleton_erpnext_connectors(
    config_store: &ConfigStore,
) -> Result<usize, ConfigStoreError> {
    let store = config_store.inner();
    let graph = config_graph_name();
    let prefix = format!("{DATA_NS}connector/erpnext/");
    let rdf_type = NamedNode::new(format!("{RDF}type")).expect("rdf:type is a valid IRI");

    // (legacy subject, label predicate) for every typed ERPNext instance at a two-segment IRI.
    let mut moves = Vec::new();
    for quad in store.quads_for_pattern(None, Some((&rdf_type).into()), None, Some((&graph).into()))
    {
        let quad = quad?;
        let (NamedOrBlankNode::NamedNode(subject), Term::NamedNode(class)) =
            (&quad.subject, &quad.object)
        else {
            continue;
        };
        let Some(slug) = subject.as_str().strip_prefix(&prefix) else {
            continue;
        };
        let Some(namespace) = class.as_str().strip_suffix(ERPNEXT_TYPE_NAME) else {
            continue;
        };
        if slug.is_empty() || slug.contains('/') {
            continue;
        }
        let label = NamedNode::new(format!("{namespace}label"))
            .expect("a class IRI's namespace plus `label` is a valid IRI");
        moves.push((subject.clone(), label));
    }
    if moves.is_empty() {
        return Ok(0);
    }

    let targets: Vec<NamedNode> = moves
        .iter()
        .map(|(legacy, _)| {
            NamedNode::new(format!("{}/{DEFAULT_LABEL}", legacy.as_str()))
                .expect("a connector IRI plus `/default` is a valid IRI")
        })
        .collect();
    for ((legacy, _), target) in moves.iter().zip(&targets) {
        let taken = store
            .quads_for_pattern(Some(target.into()), None, None, Some((&graph).into()))
            .next()
            .transpose()?
            .is_some();
        if taken {
            return Err(ConfigStoreError::LegacyErpNextLabelTaken {
                legacy: legacy.as_str().to_string(),
                target: target.as_str().to_string(),
            });
        }
    }

    for ((legacy, label), target) in moves.iter().zip(&targets) {
        let as_subject: Vec<Quad> = store
            .quads_for_pattern(Some(legacy.into()), None, None, Some((&graph).into()))
            .collect::<Result<_, _>>()?;
        let as_object: Vec<Quad> = store
            .quads_for_pattern(None, None, Some(legacy.into()), Some((&graph).into()))
            .collect::<Result<_, _>>()?;
        for quad in &as_subject {
            store.remove(quad)?;
            store.insert(&Quad::new(
                target.clone(),
                quad.predicate.clone(),
                quad.object.clone(),
                quad.graph_name.clone(),
            ))?;
        }
        for quad in &as_object {
            store.remove(quad)?;
            store.insert(&Quad::new(
                quad.subject.clone(),
                quad.predicate.clone(),
                target.clone(),
                quad.graph_name.clone(),
            ))?;
        }
        store.insert(&Quad::new(
            target.clone(),
            label.clone(),
            Literal::new_simple_literal(DEFAULT_LABEL),
            GraphName::NamedNode(graph.clone()),
        ))?;
        info!(
            legacy = %legacy.as_str(),
            target = %target.as_str(),
            "ERPNext is a labelled connector kind: moved the instance stored at {} to the label \
             '{DEFAULT_LABEL}'",
            legacy.as_str(),
        );
    }
    config_store.persist_graph(&graph)?;
    Ok(moves.len())
}
