//! `contreforts-config` — configuration's own graph store and datadir,
//! separate from `contreforts-kg`'s knowledge-graph store.
//!
//! See contreforts/contreforts-workspace#18 for the design this crate exists to satisfy, and
//! README.md for how it stores the configuration.
//!
//! D3c (contreforts/contreforts-workspace#58, comment 7904) populates this crate from the
//! generalised config-graph engine (`config_graph` module below): the 11 `*ConnectorConfig`
//! structs, the `ConnectorDescriptor` table and `write_connector`, and their thin per-kind
//! wrappers, ported from `contreforts-kg/src/config_graph.rs` to run against [`ConfigStore`]
//! instead of `contreforts_kg::GraphStore`. This crate depends on `contreforts-core` (shared
//! vocabulary, D3b) and `contreforts-declaration` (connector-instance SHACL validation, D3a) --
//! it still does not, and must not, depend on `contreforts-kg`.
//!
//! # Three classes of graph, named separately
//!
//! contreforts-workspace#18's "new requirement 1" (the config store must be able to import
//! ontologies) is explicit that the store's graph classes must be *named separately*, because they
//! have three different write policies -- collapsing any two of them makes one policy silently
//! govern data it was never argued for:
//!
//! 1. [`contreforts_core::namespaces::CONFIG_GRAPH`] -- hand-entered configuration. Written one
//!    triple at a time through [`ConfigGraph`]'s typed engine, never replaced wholesale
//!    ([`ConfigStoreError::DestructiveReplaceRefused`]). Not re-derivable by anything.
//! 2. [`PRODUCT_GRAPH`] -- build-derived declarations. Write-rejected at runtime
//!    ([`ConfigStoreError::ReservedGraphWrite`]) and rebuilt from the binary's own compiled-in
//!    Turtle at every startup ([`ConfigStore::reload_product_graph`]).
//! 3. One named graph per imported ontology, under [`IMPORTED_ONTOLOGY_GRAPH_PREFIX`] --
//!    operator-supplied vocabulary. Replaced only through [`ConfigGraph::import_ontology`], and
//!    deliberately **never** rebuilt at startup: no binary carries a copy to rebuild it from, so
//!    the mechanism that makes class 2 safe would simply destroy class 3.
//!
//! See [`IMPORTED_ONTOLOGY_GRAPH_PREFIX`]'s own doc comment for the full table and the reasoning
//! behind the third row.

pub mod config_graph;
pub mod error;
pub mod migration;
mod persistence;
mod secrets;

pub use config_graph::{
    AgentConfig, CaldavConnectorAuth, CaldavConnectorConfig, ChannelRef,
    CisoAssistantConnectorConfig, CompanyConfig, ConfigGraph, ConnectorConfig,
    ErpNextConnectorConfig, ForgejoConnectorConfig, GitlabConnectorConfig, ImportedOntologyConfig,
    KgInstanceConfig, KnowledgeBaseConfig, MatrixConnectorConfig, O365ConnectorAuth,
    O365ConnectorConfig, OntologyFormat, PennylaneConnectorConfig, Scope, SmtpConnectorConfig,
    SmtpTlsMode, SparqlTemplateConfig, StalwartConnectorConfig, TextMirrorConnectorConfig,
    VectorStoreColumnType, VectorStoreConnectorConfig, VectorStoreKind, VisioConnectorConfig,
    all_connector_kinds, imported_ontology_graph_iri, register_connector_kind,
};
pub use migration::relabel_singleton_erpnext_connectors;
// Deliberately *not* re-exported as a bare `Result` at this crate's root: this file's own
// `ConfigStoreError`-returning functions below already spell `Result<T, ConfigStoreError>` with
// two type parameters, and bringing `error::Result<T>` (one type parameter) into scope here
// would shadow `std::result::Result` for the rest of this file, breaking every one of them. The
// ported engine (`config_graph` module) imports `crate::error::Result` itself instead.
pub use error::ConfigGraphError;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contreforts_core::namespaces::{CONFIG_GRAPH, CORE_NS};
use contreforts_oxdb::io::{RdfFormat, RdfParseError, RdfParser};
use contreforts_oxdb::model::{GraphName, Literal, NamedNode, Quad, Term};
use contreforts_oxdb::spareval::{QueryEvaluationError, QueryResults};
use contreforts_oxdb::spargebra::SparqlSyntaxError;
use contreforts_oxdb::{LoaderError, QueryError, SerializerError, StorageError, Store};
use parking_lot::{ReentrantMutex, ReentrantMutexGuard};

use secrets::{Key, SecretFields, Secrets};

/// The config store's location under the per-user OS data directory.
///
/// This is **S1** of contreforts-workspace#20's durable-shape checklist: the
/// one place in this crate that spells where the store lives relative to the
/// OS data dir (`<os-data-dir>/{CONFIG_STORE_DIR_NAME}`). Changing this value
/// after any configuration has actually been written under the old name is a
/// **hand-re-entry migration** for every user who already ran with it — the
/// new path resolves to an empty store, and whatever was entered under the
/// old name is not automatically moved.
///
/// Per the repo owner's decision on contreforts-workspace#58 D2, the config
/// store lives *directly* under the OS data dir — there is no intermediate
/// parent directory. Both candidates considered (the legacy `erp-sync`, and
/// `contreforts` as its Erp*-vocabulary-retired replacement) were rejected in
/// favour of no parent segment at all. This is one whole relative path, not
/// a parent segment composed with a separate leaf name.
///
/// This decision also settles where the knowledge-graph store's location is
/// heading: it becomes configuration *held in* this store, rather than a
/// path any crate compiles in, since a future KG reached purely over HTTP
/// has no local datadir at all. Accordingly, `contreforts-config` holds no
/// knowledge of any KG path beyond what `tests/datadir.rs` needs to assert
/// distinctness from it. (The HTTP-reachable KG itself is out of scope here —
/// tracked as its own epic in contreforts/contreforts-kg#33.)
const CONFIG_STORE_DIR_NAME: &str = "config_store";

/// Reserved named graph holding the build-derived product declarations
/// (`contreforts-config-api/product`'s `PRODUCT_GRAPH_TTL`), loaded as real, queryable data
/// rather than staying only a Rust `&'static str` consumed for SHACL validation
/// (contreforts-workspace#58 D6; #19 O2, answered identically to #18 Q3).
///
/// Two enforcement points, one design: [`ConfigStore::insert_quad`] rejects any write targeting
/// this graph at the moment it is attempted, and [`ConfigStore::reload_product_graph`] is called
/// at every process startup to rebuild this graph from the binary's own compiled-in data --
/// which is what makes any edit that slips in another way (the unrestricted raw SPARQL `update`
/// route this crate does not yet constrain, tracked as D7) transient rather than permanent,
/// rather than relying on write-time rejection alone.
///
/// Kept in this crate rather than promoted to `contreforts_core::namespaces` (ruling 4 on
/// contreforts-workspace#58's D5/D6 follow-up): nothing outside `contreforts-config` needs this
/// IRI while D7 (constraining the raw SPARQL route against it) and D8 (consumer rewiring) are out
/// of scope.
///
/// Distinct from [`contreforts_core::namespaces::CONFIG_GRAPH`] -- loading this graph must never
/// mix build-derived declarations into hand-entered configuration data.
pub const PRODUCT_GRAPH: &str = "https://contreforts.ds-labs.org/data/graph/product";

/// Prefix under which every **imported ontology** gets its own named graph
/// (contreforts-workspace#18, "New requirement 1 -- config must be able to import ontologies",
/// added to that issue in the 2026-07-26 design session; #19 D2 is where the requirement
/// originates, as an *alignment target* for extension terms).
///
/// This is the **third** kind of graph living in the config store, and the issue is explicit that
/// the three must be named separately because they have three different write policies:
///
/// | graph | origin | write policy |
/// |---|---|---|
/// | [`contreforts_core::namespaces::CONFIG_GRAPH`] | hand-entered by an operator | read-write through the typed engine; never replaced wholesale |
/// | [`PRODUCT_GRAPH`] | build-derived, compiled into the binary | reserved: write-rejected, and rebuilt from scratch at every startup |
/// | `{IMPORTED_ONTOLOGY_GRAPH_PREFIX}{label}` | operator-supplied vocabulary | replaced only through [`config_graph::ConfigGraph::import_ontology`]; **never** rebuilt at startup |
///
/// The third row is the one this constant exists for, and its "never rebuilt at startup" is the
/// whole point: an imported ontology is operator-supplied data, not a build artifact. Reloading it
/// at startup -- the mechanism that makes [`PRODUCT_GRAPH`] safe -- would silently destroy it,
/// because no binary carries a copy to reload it *from*. It is durable in exactly the sense this
/// issue exists to create: it survives a KG drop-and-re-sync, because it does not live in the KG
/// store at all.
///
/// One graph per ontology, not one shared graph, so that re-importing or removing one vocabulary
/// cannot disturb another -- `import_ontology` clears its target graph before loading, and a
/// shared graph would make that clear destroy every other import.
///
/// The trailing slash is load-bearing: the prefix must be a *proper* prefix of every ontology
/// graph IRI so that `starts_with` is a sound membership test, the same way an instance's
/// `iri_prefix` is (contreforts-workspace#18: "the per-instance IRI prefix is what makes the guard
/// decidable"). `tests/imported_ontology.rs` pins that this prefix can never collide with
/// [`PRODUCT_GRAPH`] or [`contreforts_core::namespaces::CONFIG_GRAPH`].
pub const IMPORTED_ONTOLOGY_GRAPH_PREFIX: &str =
    "https://contreforts.ds-labs.org/data/graph/ontology/";

/// The graph holding the mark that the Turtle files of an earlier version were imported. It is the
/// store's own: whoever takes raw writes must refuse it, as without the mark the next
/// [`ConfigStore::open`] imports those files again.
pub const IMPORT_MARK_GRAPH: &str = "https://contreforts.ds-labs.org/data/graph/config-store";

/// Env var used to override the config store's datadir, mirroring
/// `contreforts-core::GraphConfig`'s `GRAPH_STORE_PATH` but with its own name
/// so the two stores' overrides never collide.
const CONFIG_STORE_PATH_ENV: &str = "CONFIG_STORE_PATH";

/// Where [`ConfigStore::open_with_secrets`] keeps the secrets, in the datadir.
const SECRETS_DIR: &str = "secrets";

/// Configuration for `contreforts-config`'s own store (system-independent).
///
/// # Resolution precedence
///
/// Mirrors `contreforts-core::GraphConfig::from_env`'s precedence
/// (`crates/contreforts-core/src/config.rs`) for the first two steps, with a
/// distinct env var and leaf directory so the two stores never resolve to the
/// same path — but **deliberately diverges on the third step**:
/// 1. `CONFIG_STORE_PATH` env var — explicit override, empty is treated as
///    unset.
/// 2. The per-user OS data directory —
///    `<data_dir>/config_store`, with no intermediate parent directory (see
///    `CONFIG_STORE_DIR_NAME`'s doc comment).
/// 3. **No further fallback.** If no OS data directory can be determined,
///    resolution fails with [`ConfigStoreError::NoDataDir`] rather than
///    silently writing configuration into the current working directory.
///
/// `contreforts-core::GraphConfig` keeps its own `./graph_store`
/// current-directory fallback (`crates/contreforts-core/src/config.rs:49`) —
/// that is intentional and is not a discrepancy to "fix" by making the two
/// consistent. The knowledge-graph store's contents are re-derived from
/// connectors on every sync, so a CWD-dependent location that is occasionally
/// wrong costs a re-sync; the config store's contents are entered by hand and
/// are not re-derivable, so the same silent fallback would risk configuration
/// written somewhere nobody looks — the most expensive form of
/// contreforts-workspace#18's recurring defect. The knowledge-graph store's
/// own CWD-fallback question, and whether it should keep it, is tracked
/// separately in contreforts/contreforts-kg#33.
#[derive(Debug, Clone)]
pub struct ConfigStoreConfig {
    pub config_store_path: String,
}

impl ConfigStoreConfig {
    /// Resolve the store path following the documented precedence
    /// (`CONFIG_STORE_PATH` override → per-user OS data dir → named error).
    ///
    /// Returns [`ConfigStoreError::NoDataDir`] when `CONFIG_STORE_PATH` is
    /// unset (or empty) and no per-user OS data directory can be determined —
    /// never a silent fallback to the current working directory.
    pub fn from_env() -> Result<Self, ConfigStoreError> {
        Ok(Self {
            config_store_path: resolve_store_path(std::env::var_os(CONFIG_STORE_PATH_ENV))?,
        })
    }

    /// The per-user default store directory, ignoring any `CONFIG_STORE_PATH`
    /// override: `<os-data-dir>/config_store` (no intermediate parent
    /// directory).
    ///
    /// Returns [`ConfigStoreError::NoDataDir`] when no OS data directory can
    /// be determined — see this struct's doc comment for why that is an
    /// error here rather than a current-directory fallback.
    pub fn per_user_default() -> Result<PathBuf, ConfigStoreError> {
        per_user_default_from(dirs::data_dir())
    }
}

/// Apply the resolution precedence given the (possibly unset/empty) override.
/// Split out from [`ConfigStoreConfig::from_env`] so it can be unit-tested
/// without mutating the process environment.
fn resolve_store_path(override_var: Option<OsString>) -> Result<String, ConfigStoreError> {
    if let Some(val) = override_var
        && !val.is_empty()
    {
        return Ok(val.to_string_lossy().into_owned());
    }
    Ok(ConfigStoreConfig::per_user_default()?
        .to_string_lossy()
        .into_owned())
}

/// Apply the OS-data-dir resolution given an injected (possibly absent) data
/// directory. Split out from [`ConfigStoreConfig::per_user_default`] so the
/// no-data-dir error path can be unit-tested without touching real process
/// environment (`HOME` / `XDG_DATA_HOME`), mirroring why [`resolve_store_path`]
/// takes its override as a parameter.
fn per_user_default_from(data_dir: Option<PathBuf>) -> Result<PathBuf, ConfigStoreError> {
    data_dir
        .map(|d| d.join(CONFIG_STORE_DIR_NAME))
        .ok_or(ConfigStoreError::NoDataDir)
}

/// The error a config store can fail to open, or a datadir fail to resolve, with.
///
/// An unusable path must produce this named error — never a panic, never a
/// silent fallback to a temp directory or the current directory.
/// Configuration written somewhere nobody looks is the most expensive form of
/// contreforts-workspace#18's recurring defect.
#[derive(thiserror::Error, Debug)]
pub enum ConfigStoreError {
    /// [`ConfigStore::open`]'s datadir could not be created or is unusable (for example, a
    /// regular file occupies where a directory component is required), or another process, or
    /// another [`ConfigStore`] of this one, has it open.
    #[error("cannot open config store at {path}: {source}")]
    Open {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error(
        "cannot determine a per-user OS data directory to place the config store in; \
         set CONFIG_STORE_PATH explicitly to an absolute path"
    )]
    NoDataDir,

    /// A `SELECT` handed to [`ConfigStore::select`] was not valid SPARQL -- distinct from a
    /// query that parses and simply matches nothing (`Ok(vec![])`), per that method's own doc
    /// comment.
    #[error("SPARQL syntax error: {0}")]
    SparqlSyntax(#[from] SparqlSyntaxError),

    /// A `SELECT` handed to [`ConfigStore::select`] parsed but failed during evaluation.
    #[error("SPARQL evaluation error: {0}")]
    SparqlEvaluation(#[from] QueryEvaluationError),

    /// A `SELECT` handed to [`ConfigStore::select`] failed for another reason.
    #[error("query error: {0}")]
    Query(QueryError),

    /// The underlying store failed a write (e.g. [`ConfigStore::remove_quad`], or a
    /// direct `ConfigStore::inner()` insert/remove) -- not related to `open`'s own [`Self::Open`]
    /// path-resolution failure above.
    #[error("store error: {0}")]
    Storage(#[from] StorageError),

    /// [`ConfigStore::insert_quad`] refused to write into [`PRODUCT_GRAPH`] -- it is reserved for
    /// build-derived product declarations, reloaded from scratch at every startup
    /// (contreforts-workspace#58 D6; #19 O2). Naming the graph in the message is what lets
    /// `tests/reserved_product_graph.rs`'s rejection tests assert the guard is specific to this
    /// one graph rather than one that rejects every write outright.
    #[error(
        "cannot write into the reserved product graph <{graph}>: it holds build-derived \
         declarations, is reloaded from scratch at every startup, and is not writable at runtime"
    )]
    ReservedGraphWrite { graph: String },

    /// [`ConfigStore::reload_product_graph`] was handed Turtle that failed to parse, or the
    /// underlying store failed the load -- distinct from [`Self::Storage`] because this always
    /// originates from that one call, never from an ordinary quad write.
    #[error("failed to load the reserved product graph: {0}")]
    ProductGraphLoad(#[from] LoaderError),

    /// [`ConfigStore::replace_named_graph`] / [`ConfigStore::clear_named_graph`] refused to
    /// operate on [`contreforts_core::namespaces::CONFIG_GRAPH`]. Both methods *replace* a graph's
    /// whole contents; pointed at the config graph that is a one-call wipe of every company,
    /// connector, agent, KB and KG-instance record an operator ever hand-entered -- the single
    /// most expensive thing this store holds, and the one thing in it that is not re-derivable
    /// (contreforts-workspace#18's whole premise). Ordinary, triple-at-a-time config writes go
    /// through [`ConfigStore::insert_quad`] and are unaffected.
    #[error(
        "refusing to replace the configuration graph <{graph}> wholesale: it holds \
         hand-entered, non-regenerable configuration and is only ever written one triple at a \
         time through the typed config engine"
    )]
    DestructiveReplaceRefused { graph: String },

    /// [`ConfigStore::replace_named_graph`] was handed a payload that parsed cleanly but yielded
    /// zero triples. Refused *before* the target graph is cleared, so an empty (or
    /// wrong-format-but-still-parseable, e.g. an HTML 404 body fed to the N-Triples parser, which
    /// yields no triples rather than an error) payload cannot silently destroy a previous import
    /// and report success. "Absence presenting as success" is this epic's recurring defect; here
    /// it would be silent data loss.
    #[error(
        "refusing to replace <{graph}>: the payload parsed successfully but contains zero \
         triples -- an empty replacement would destroy the graph's current contents and \
         report success"
    )]
    EmptyGraphPayload { graph: String },

    /// [`ConfigStore::replace_named_graph`] could not parse its payload. Distinct from
    /// [`Self::ProductGraphLoad`], which can only ever originate from
    /// [`ConfigStore::reload_product_graph`]'s own compiled-in Turtle: this one is always an
    /// *operator-supplied* file, so it is a client error (HTTP 400 in `contreforts-config-api`),
    /// not a server fault.
    #[error("failed to parse the supplied RDF: {0}")]
    RdfParse(#[from] RdfParseError),

    /// The key file of [`ConfigStore::open_with_secrets`] can't be used.
    #[error("cannot use the key file {path}: {reason}")]
    SecretsKey { path: PathBuf, reason: String },

    /// The declarations don't say which fields are secret.
    #[error("cannot tell from the connector declarations which fields are secret: {reason}")]
    SecretDeclarations { reason: String },

    /// The encrypted secrets can't be opened, read or written.
    #[error("the secrets in {path}: {reason}")]
    Secrets { path: PathBuf, reason: String },

    /// The secrets of this datadir are encrypted, and it was opened without their key.
    #[error(
        "the secrets of {path} are encrypted: open it with their key file \
         (ConfigStore::open_with_secrets)"
    )]
    SecretsKeyRequired { path: PathBuf },

    /// `secrets` belongs to a configuration that is gone from `store`.
    #[error(
        "{path} has secrets but no configuration that uses them: put back the `store` directory \
         they belong to, or remove `secrets` to start anew"
    )]
    SecretsWithoutConfiguration { path: PathBuf },

    /// The configuration points at a secret that is not there, or is another field's.
    #[error(
        "the secret <{predicate}> of <{subject}> is not among the encrypted ones: `store` and \
         `secrets` must come from the same datadir or backup"
    )]
    MissingSecret { subject: String, predicate: String },

    /// A field that is not secret was given a value that would be taken for a secret's reference.
    #[error("a value cannot start with \"urn:contreforts:secret:\"")]
    ReservedValue,

    /// [`ConfigStore::export_turtle`] failed, most often to write its output.
    #[error("cannot export the configuration: {0}")]
    Export(#[from] SerializerError),

    /// [`ConfigStore::open`] found a RocksDB store in the datadir and nothing newer. Opened as if
    /// it were new, it would look like an empty configuration.
    #[error(
        "{path} holds a RocksDB store, which this version cannot read, and no configuration was \
         found to import. Export it with `oxigraph dump --location {path} --graph {CONFIG_GRAPH} \
         --format ttl --file {path}/config_graph.ttl.tmp`, then rename that file to \
         config_graph.ttl, or use another datadir. This leaves out imported ontologies: before \
         renaming, dump each one's graph the same way to {path}/ontologies/<label>.ttl"
    )]
    RocksDbDatadir { path: PathBuf },

    /// [`ConfigStore::open`] found a store that an earlier version wrote with oxnative.
    #[error(
        "{path} was written by an earlier version, with oxnative. Convert it once with \
         `contreforts-oxdb-convert config {path} <new datadir>` (plus `--key <key file>` if it has \
         a `secrets` directory), then use the new datadir. This one is left as it is"
    )]
    OxnativeDatadir { path: PathBuf },

    /// [`ConfigStore::open`] found an ERPNext instance stored at the old two-segment singleton IRI
    /// `connector/erpnext/{slug}` while `connector/erpnext/{slug}/default`, where it would move
    /// to, already holds an instance. Refused rather than merged: which of the two holds the
    /// right credentials is for an operator to decide. Remove one of them (or give the
    /// `default` instance another label) and start again. See
    /// [`migration::relabel_singleton_erpnext_connectors`].
    #[error(
        "ERPNext is a labelled connector kind now: the instance stored at <{legacy}> would move \
         to <{target}>, which already holds an instance -- refusing to merge the two; remove \
         one of them from the config graph (from config_graph.ttl if it was not imported yet) \
         and start again"
    )]
    LegacyErpNextLabelTaken { legacy: String, target: String },

    /// [`ConfigStore::open`] found a Turtle file of an earlier version that fails to parse, and
    /// none of its last `attempted` backup generations parse either. Refused rather than silently starting
    /// that graph empty -- this crate's recurring rule (contreforts-workspace#18) applied to
    /// storage corruption instead of an unusable path.
    #[error(
        "config data at {path} is corrupt, and none of its last {attempted} backup(s) could \
         be recovered either -- refusing to start with this graph silently emptied, since the \
         data may still be recoverable by hand; last parse error: {reason}"
    )]
    CorruptGraphFile {
        path: PathBuf,
        attempted: usize,
        reason: String,
    },
}

/// Quads to change together: the graphs in `clear` are emptied, then `remove` and `insert` apply,
/// in that order.
#[derive(Default)]
pub(crate) struct Change {
    pub(crate) clear: Vec<NamedNode>,
    pub(crate) remove: Vec<Quad>,
    pub(crate) insert: Vec<Quad>,
}

/// Refuses the datadir `path` if one of its two stores was written by oxnative, which marks its
/// directories with this file. Before anything is created there.
fn refuse_oxnative(path: &Path) -> Result<(), ConfigStoreError> {
    let marked = |directory| path.join(directory).join("OXNATIVE").exists();
    if ["store", SECRETS_DIR].into_iter().any(marked) {
        return Err(ConfigStoreError::OxnativeDatadir {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

fn product_graph() -> NamedNode {
    NamedNode::new(PRODUCT_GRAPH).expect("PRODUCT_GRAPH is a valid IRI")
}

/// In [`IMPORT_MARK_GRAPH`]: the Turtle files of an earlier version, if there were any, have been
/// imported. Without it a configuration emptied since would be filled again from them.
fn imported_mark() -> Quad {
    let node = |iri: String| NamedNode::new(iri).expect("a constant IRI is valid");
    let graph = node(IMPORT_MARK_GRAPH.to_string());
    Quad::new(
        graph.clone(),
        node(format!("{CORE_NS}turtleFilesImported")),
        Literal::from(true),
        graph,
    )
}

/// Configuration's own persistent graph store, wrapping an `Arc<Store>` so
/// it can be cloned cheaply and shared across the process, independent of
/// `contreforts-kg`'s knowledge-graph store.
#[derive(Clone)]
pub struct ConfigStore {
    store: Arc<Store>,
    /// The datadir this store was opened at, always `Some`.
    path: Option<PathBuf>,
    /// See [`Self::lock_writes`].
    writing: Arc<ReentrantMutex<()>>,
    /// Where the connectors' secrets are, if the store was opened with them.
    secrets: Option<Arc<Secrets>>,
}

impl ConfigStore {
    /// Open or create the config store in the datadir `path`: a contreforts-oxdb store in its `store`
    /// directory, which one process at a time can hold open.
    ///
    /// Returns [`ConfigStoreError::Open`] — never panics, never silently
    /// falls back to a temp or current directory — when `path` cannot be
    /// used (for example, a regular file occupies where a directory
    /// component is required, or another process has it open).
    ///
    /// The first time, the Turtle files an earlier version kept in `path` are imported, in one
    /// transaction with the mark that they were; they are left as they are. A datadir older still,
    /// which holds a RocksDB store and from which no configuration is read, is refused
    /// ([`ConfigStoreError::RocksDbDatadir`]), and so is one whose store is on oxnative
    /// ([`ConfigStoreError::OxnativeDatadir`]).
    ///
    /// [`PRODUCT_GRAPH`] starts empty until a caller reloads it from the binary's own compiled-in
    /// Turtle ([`Self::reload_product_graph`]).
    ///
    /// An ERPNext instance stored at the old singleton IRI moves to the label `default`
    /// ([`migration::relabel_singleton_erpnext_connectors`]), refusing with
    /// [`ConfigStoreError::LegacyErpNextLabelTaken`] when that label is already taken. An import
    /// that is refused is not committed, so the files can be edited.
    ///
    /// The connectors' secrets are stored in clear; see [`Self::open_with_secrets`]. A datadir that
    /// was opened with that is refused ([`ConfigStoreError::SecretsKeyRequired`]).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ConfigStoreError> {
        let path = path.as_ref();
        refuse_oxnative(path)?;
        if path.join(SECRETS_DIR).exists() {
            return Err(ConfigStoreError::SecretsKeyRequired {
                path: path.to_path_buf(),
            });
        }
        Self::open_datadir(path, None)
    }

    /// As [`Self::open`], with the connectors' secrets encrypted in the datadir's `secrets`
    /// directory, under the key in `key_file`: exactly 32 random bytes, not readable by everyone.
    ///
    /// `declarations` is the Turtle that [`contreforts_declaration::ConnectorValidator::new`] takes
    /// too. The fields it declares `contreforts:secret true` are the secret ones, as are those of
    /// the kinds this crate knows when no declaration is in force for them. Saving a connector of a
    /// declared kind that is not in it is refused, since its secrets would be stored in clear.
    ///
    /// Secrets that the store holds in clear move to `secrets`, and leave the files of `store` before
    /// this returns.
    ///
    /// Without the key file the secrets are lost. **Keep it apart from the datadir's backups.**
    pub fn open_with_secrets(
        path: impl AsRef<Path>,
        key_file: impl AsRef<Path>,
        declarations: &str,
    ) -> Result<Self, ConfigStoreError> {
        // Before anything is created.
        let fields = SecretFields::from_declarations(declarations)?;
        let key = Key::read(key_file.as_ref())?;
        Self::open_datadir(path.as_ref(), Some((key, fields)))
    }

    fn open_datadir(
        path: &Path,
        secrets: Option<(Key, SecretFields)>,
    ) -> Result<Self, ConfigStoreError> {
        let unusable = |source| ConfigStoreError::Open {
            path: path.to_path_buf(),
            source,
        };
        refuse_oxnative(path)?;
        std::fs::create_dir_all(path).map_err(unusable)?;
        let directory = path.join("store");
        // Read before the store is created, so that a refusal leaves the datadir as it was.
        let import = (!directory.exists())
            .then(|| Self::read_import(path))
            .transpose()?;
        let store = Store::open(&directory).map_err(|e| unusable(std::io::Error::other(e)))?;
        if let Some(file) = store.stats().rejected_log {
            tracing::warn!(path = %path.display(), file = %file.display(), "config store: the end of its log could not be read and was put in this file. After a crash it is a change that was never confirmed, and the file can be removed; without one, the disk damaged the last change");
        }
        let mut this = Self::over(store, path);

        let mark = imported_mark();
        let new = !this.store.contains(&mark)?;
        if let Some((key, fields)) = secrets {
            let secrets = Secrets::open(&path.join(SECRETS_DIR), key, fields)?;
            if new && secrets.in_use()? {
                return Err(ConfigStoreError::SecretsWithoutConfiguration {
                    path: path.to_path_buf(),
                });
            }
            secrets.check_and_sweep(&this.configuration()?)?;
            this.secrets = Some(Arc::new(secrets));
        } else {
            secrets::refuse_references(&this.configuration()?, path)?;
        }
        if new {
            let mut insert = match import {
                Some(quads) => quads,
                None => Self::read_import(path)?,
            };
            if this.secrets.is_none() {
                secrets::refuse_references(&insert, path)?;
            }
            insert.push(mark);
            this.apply(Change {
                insert,
                ..Change::default()
            })?;
        }
        this.store.clear_graph(&product_graph())?;
        migration::relabel_singleton_erpnext_connectors(&this)?;
        if let Some(secrets) = &this.secrets {
            if !secrets.in_use()? {
                secrets.set_in_use()?;
            }
            let clear = secrets.in_clear(this.configuration()?);
            if !clear.is_empty() {
                let count = clear.len();
                this.apply(Change {
                    remove: clear.clone(),
                    insert: clear,
                    ..Change::default()
                })?;
                // Rewrites the files, which would keep them for a day otherwise.
                this.store.optimize()?;
                tracing::warn!(path = %path.display(), count, "config store: secrets that were stored in clear are now encrypted; older backups and Turtle files still hold them");
            }
        }

        Ok(this)
    }

    /// The triples of [`CONFIG_GRAPH`].
    fn configuration(&self) -> Result<Vec<Quad>, ConfigStoreError> {
        let graph = NamedNode::new(CONFIG_GRAPH).expect("CONFIG_GRAPH is a valid IRI");
        let quads = self
            .store
            .quads_for_pattern(None, None, None, Some((&graph).into()));
        Ok(quads.collect::<Result<_, _>>()?)
    }

    /// `value`, which the graph holds for `subject` and `predicate`, or the secret it stands for.
    /// The caller holds [`Self::lock_reads`] since before it read `value`.
    pub(crate) fn reveal(
        &self,
        subject: &str,
        predicate: &str,
        value: String,
    ) -> Result<String, ConfigStoreError> {
        match &self.secrets {
            Some(secrets) if secrets::is_reference(&value) => {
                secrets.reveal(subject, predicate, &value)
            }
            _ => Ok(value),
        }
    }

    /// Keeps a secret from being replaced between reading where it is and reading it.
    pub(crate) fn lock_reads(&self) -> Option<ReentrantMutexGuard<'_, ()>> {
        self.secrets.is_some().then(|| self.lock_writes())
    }

    /// Whether it is known which fields of the declared connector class `class` are secret, or does
    /// not matter.
    pub(crate) fn knows_secrets_of(&self, class: &str) -> bool {
        let secrets = self.secrets.as_ref();
        secrets.is_none_or(|s| s.fields().declares(class))
    }

    fn over(store: Store, path: &Path) -> Self {
        Self {
            store: Arc::new(store),
            path: Some(path.to_path_buf()),
            writing: Arc::default(),
            secrets: None,
        }
    }

    /// What the Turtle files in the datadir `path` give the store, ERPNext instances relabelled.
    fn read_import(path: &Path) -> Result<Vec<Quad>, ConfigStoreError> {
        let quads = persistence::read_turtle_files(path)?;
        if quads.is_empty() {
            // RocksDB's own file: opened as new, its configuration would look empty.
            if path.join("CURRENT").exists() {
                return Err(ConfigStoreError::RocksDbDatadir {
                    path: path.to_path_buf(),
                });
            }
            return Ok(quads);
        }
        tracing::info!(path = %path.display(), triples = quads.len(), "config store: importing the Turtle files of an earlier version");
        // Relabelled in memory: a refusal must come before anything is committed.
        let staging = Self::over(Store::new(), path);
        staging.apply(Change {
            insert: quads,
            ..Change::default()
        })?;
        migration::relabel_singleton_erpnext_connectors(&staging)?;
        Ok(staging.store.iter().collect::<Result<_, _>>()?)
    }

    /// Keeps the other writers of this store out, those of its clones included. The store runs
    /// one transaction at a time, but a method that reads before it writes must not have another one
    /// in between: it holds this from its first read to its commit. Reentrant, as such methods call
    /// each other.
    pub(crate) fn lock_writes(&self) -> ReentrantMutexGuard<'_, ()> {
        self.writing.lock()
    }

    /// Borrow the underlying store. Writes through it go around the lock that the methods of this
    /// crate share, and can interleave with them.
    pub fn inner(&self) -> &Store {
        &self.store
    }

    /// Makes `change` as a whole, or not at all, and returns once it is safely on disk. A reader
    /// sees the store before it or after it.
    ///
    /// After an error readers don't see it, but if it was the disk that failed, it can be there after
    /// a restart.
    pub(crate) fn apply(&self, change: Change) -> Result<(), ConfigStoreError> {
        let _writing = self.lock_writes();
        let Some(secrets) = &self.secrets else {
            return self.commit(&change);
        };
        let sealed = secrets.seal(change, |quad| {
            let held = self.store.quads_for_pattern(
                Some((&quad.subject).into()),
                Some((&quad.predicate).into()),
                None,
                Some((&quad.graph_name).into()),
            );
            Ok(held.collect::<Result<_, _>>()?)
        })?;
        // After an error the graph may point at the old secrets or the new ones: both stay.
        self.commit(&sealed.change)?;
        secrets.made(&sealed);
        Ok(())
    }

    fn commit(&self, change: &Change) -> Result<(), ConfigStoreError> {
        let mut transaction = self.store.start_transaction()?;
        for graph in &change.clear {
            transaction.clear_graph(graph)?;
        }
        for quad in &change.remove {
            transaction.remove(quad)?;
        }
        for quad in &change.insert {
            transaction.insert(quad)?;
        }
        Ok(transaction.commit()?)
    }

    /// Copies what the store holds now to the new datadir `path`, which [`Self::open`] can then
    /// open. It works while the store is in use, and refuses a `path` that already holds one.
    ///
    /// The copy holds the connectors' secrets as the store does, in clear or encrypted with the same
    /// key, but none that were replaced or removed. The files of the live store can keep those for
    /// one day.
    pub fn backup(&self, path: impl AsRef<Path>) -> Result<(), ConfigStoreError> {
        let path = path.as_ref();
        let unusable = |path: &Path, source| ConfigStoreError::Open {
            path: path.to_path_buf(),
            source,
        };
        std::fs::create_dir_all(path).map_err(|e| unusable(path, e))?;
        let directory = path.join("store");
        for directory in [&directory, &path.join(SECRETS_DIR)] {
            if directory.exists() {
                let taken = std::io::ErrorKind::AlreadyExists.into();
                return Err(unusable(directory, taken));
            }
        }
        // The two copies must be of one moment.
        let _reading = self.lock_reads();
        // Written beside, then renamed: a copy that is cut off is not taken for a backup.
        let partial = path.join("store.partial");
        std::fs::create_dir(&partial).map_err(|e| unusable(&partial, e))?;
        if let Err(error) = self.copy_into(&partial) {
            let _ = std::fs::remove_dir_all(&partial);
            return Err(error);
        }
        if let Some(secrets) = &self.secrets {
            let partial_secrets = path.join("secrets.partial");
            let directory = path.join(SECRETS_DIR);
            let copied = std::fs::create_dir(&partial_secrets)
                .map_err(|e| unusable(&partial_secrets, e))
                .and_then(|()| secrets.copy_to(&partial_secrets))
                .and_then(|()| {
                    std::fs::rename(&partial_secrets, &directory)
                        .map_err(|e| unusable(&directory, e))
                });
            if let Err(error) = copied {
                let _ = std::fs::remove_dir_all(&partial_secrets);
                let _ = std::fs::remove_dir_all(&partial);
                return Err(error);
            }
        }
        // Last: without `store`, `secrets` alone is refused.
        std::fs::rename(&partial, &directory).map_err(|e| unusable(&directory, e))
    }

    /// Writes the current quads to a new store at `directory`. Not a copy of the files, which can
    /// still hold replaced and removed secrets.
    fn copy_into(&self, directory: &Path) -> Result<(), ConfigStoreError> {
        let copy = Store::open(directory)?;
        let mut transaction = copy.start_transaction()?;
        // One iterator reads one state of the store.
        for quad in self.store.iter() {
            transaction.insert(&quad?)?;
        }
        Ok(transaction.commit()?)
    }

    /// Writes [`CONFIG_GRAPH`] as Turtle, to read or compare it. It holds the connectors' secrets in
    /// clear, unless they are encrypted: it then only says where they are, and can't be imported.
    pub fn export_turtle(&self, output: impl Write) -> Result<(), ConfigStoreError> {
        let graph = NamedNode::new(CONFIG_GRAPH).expect("CONFIG_GRAPH is a valid IRI");
        self.store
            .dump_graph_to_writer(&graph, RdfFormat::Turtle, output)?;
        Ok(())
    }

    /// The filesystem path this store was opened at.
    ///
    /// contreforts-workspace#58 D8 part 2b: this struct used to have a second constructor,
    /// `from_arc`, that wrapped an already-open `Arc<Store>` with no path of its own -- a bridge
    /// for `contreforts-kg`'s `config_graph` re-export shim, back when one physical Oxigraph
    /// store held both a user's config graph and knowledge graph. That shim (and its only
    /// caller of `from_arc`, `contreforts-config-api/src/routes/graph.rs`'s `list_kg_instances`
    /// helper) is deleted now that every `ConfigGraph` consumer resolves its instance from this
    /// crate directly -- `from_arc` is deleted with it, per comment 7791's ruling 2 ("if it
    /// outlives D8, that is a defect, not a design"). [`Self::open`] is this struct's only
    /// constructor now, so this always returns `Some` in practice -- still `Option<&Path>`
    /// rather than narrowed to `&Path`, since that would be an unrelated public API change.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Execute a SPARQL `SELECT` query, returning solutions as `(variable name, value)` rows.
    ///
    /// Modeled on `crates/contreforts-kg/src/query.rs`'s `QueryEngine::select` -- the one of its
    /// two methods the ported config-graph engine actually calls (7 sites; `ask` is never used,
    /// contreforts-workspace#58 comment 7904). A query that parses and legitimately matches
    /// nothing returns `Ok(vec![])`, never an error -- `fetch_connector`'s "no such connector yet"
    /// path depends on being able to tell that apart from a malformed query, which is `Err`.
    pub fn select(&self, sparql: &str) -> Result<Vec<Vec<(String, String)>>, ConfigStoreError> {
        let results = self.store.query(sparql).map_err(|e| match e {
            QueryError::Syntax(e) => ConfigStoreError::from(e),
            QueryError::Evaluation(e) => e.into(),
            e => ConfigStoreError::Query(e),
        })?;
        match results {
            QueryResults::Solutions(solutions) => {
                let mut rows = Vec::new();
                for solution in solutions {
                    let solution = solution?;
                    let mut row = Vec::new();
                    for (var, term) in solution.iter() {
                        let val = match term {
                            Term::Literal(l) => l.value().to_string(),
                            // Bare IRI, not `<...>`-wrapped Turtle-serialization syntax --
                            // matching `QueryEngine::select`'s own behaviour (contreforts-kg#30).
                            Term::NamedNode(n) => n.as_str().to_string(),
                            _ => term.to_string(),
                        };
                        row.push((var.as_str().to_string(), val));
                    }
                    rows.push(row);
                }
                Ok(rows)
            }
            _ => Ok(Vec::new()),
        }
    }

    /// Remove exactly one quad (subject, predicate, object, named graph) -- not the whole
    /// subject, and not a sibling predicate on the same subject.
    ///
    /// Modeled on `crates/contreforts-kg/src/store.rs`'s `GraphStore::remove_quad`, the one of
    /// its several helpers the ported engine actually calls (4 sites; every other write already
    /// goes through [`Self::inner`] directly, contreforts-workspace#58 comment 7904). Removing an
    /// absent quad is a no-op, not an error.
    pub fn remove_quad(
        &self,
        subject: &NamedNode,
        predicate: &NamedNode,
        object: &Term,
        graph: &NamedNode,
    ) -> Result<(), ConfigStoreError> {
        self.apply(Change {
            remove: vec![Quad::new(
                subject.clone(),
                predicate.clone(),
                object.clone(),
                GraphName::NamedNode(graph.clone()),
            )],
            ..Change::default()
        })
    }

    /// Write one quad, refusing to target [`PRODUCT_GRAPH`] (contreforts-workspace#58 D6; #19
    /// O2). This is the write-time half of that invariant; [`Self::reload_product_graph`], called
    /// at every startup, is what makes any edit that reaches the reserved graph another way (the
    /// raw SPARQL `update` route this crate does not yet constrain -- D7) transient rather than
    /// permanent. A write targeting any other, ordinary named graph succeeds exactly as a direct
    /// `inner().insert(...)` would.
    pub fn insert_quad(
        &self,
        subject: &NamedNode,
        predicate: &NamedNode,
        object: &Term,
        graph: &NamedNode,
    ) -> Result<(), ConfigStoreError> {
        if graph.as_str() == PRODUCT_GRAPH {
            return Err(ConfigStoreError::ReservedGraphWrite {
                graph: PRODUCT_GRAPH.to_string(),
            });
        }
        self.apply(Change {
            insert: vec![Quad::new(
                subject.clone(),
                predicate.clone(),
                object.clone(),
                GraphName::NamedNode(graph.clone()),
            )],
            ..Change::default()
        })
    }

    /// Rebuild [`PRODUCT_GRAPH`] from `ttl`, replacing whatever it held before
    /// (contreforts-workspace#58 D6; #19 O2). Meant to be called once at every process startup,
    /// from the binary's own compiled-in product declarations: because this always clears the
    /// graph first rather than merging into it, any edit that slipped past
    /// [`Self::insert_quad`]'s guard another way does not survive the next restart -- the reload
    /// is what turns "rejected at write time" into "gone even when it wasn't."
    pub fn reload_product_graph(&self, ttl: &str) -> Result<(), ConfigStoreError> {
        let graph = product_graph();
        let _writing = self.lock_writes();
        let mut transaction = self.store.start_transaction()?;
        transaction.clear_graph(&graph)?;
        let parser = RdfParser::from_format(RdfFormat::Turtle).with_default_graph(graph);
        transaction.load_from_reader(parser, ttl.as_bytes())?;
        Ok(transaction.commit()?)
    }

    /// Replace `graph`'s entire contents with `data`, parsed as `format`. Returns the number of
    /// triples the graph holds afterwards.
    ///
    /// The write path for an **imported ontology** (contreforts-workspace#18, new requirement 1).
    /// Refuses [`PRODUCT_GRAPH`] (reserved; [`Self::reload_product_graph`] is its only sanctioned
    /// writer) and [`contreforts_core::namespaces::CONFIG_GRAPH`] (see
    /// [`ConfigStoreError::DestructiveReplaceRefused`]).
    ///
    /// **Parse first, write second -- deliberately, and at the cost of one in-memory copy of the
    /// payload.** The previous contents are operator-supplied: a rejected import must change nothing
    /// at all, and an empty one must be told from a full one before anything is cleared.
    /// `tests/imported_ontology.rs`'s `a_malformed_payload_leaves_the_previous_import_intact` is
    /// what holds this in place.
    ///
    /// The count returned is read back **from the store**, not taken from `quads.len()`. A payload
    /// that repeats a triple parses to more quads than the graph ends up holding, and returning
    /// the parsed count would make every later "does the graph still hold what we imported?" check
    /// fail forever on such a file.
    pub fn replace_named_graph(
        &self,
        graph: &NamedNode,
        format: RdfFormat,
        data: &[u8],
    ) -> Result<usize, ConfigStoreError> {
        self.reject_non_replaceable_graph(graph)?;

        // `without_named_graphs` is the load-bearing half of this parser configuration: a
        // quad-bearing payload (TriG, N-Quads) would otherwise be free to place triples in graphs
        // the caller never named -- including, given the right file, the very reserved graph the
        // guard above just refused as a target. Refusing such a file outright is the only answer
        // that keeps "the guard checks one IRI" sound.
        let parser = RdfParser::from_format(format)
            .with_default_graph(GraphName::NamedNode(graph.clone()))
            .without_named_graphs();

        // `SliceQuadParser`'s item error type is `RdfSyntaxError`, not `RdfParseError`, so this
        // cannot lean on `?`'s single implicit conversion -- the widening to `RdfParseError` (the
        // type `ConfigStoreError::RdfParse` carries, chosen to match `contreforts_oxdb::io`'s own public
        // parse error rather than its syntax-only inner half) has to be spelled out.
        let mut quads: Vec<Quad> = Vec::new();
        for parsed in parser.for_slice(data) {
            quads.push(parsed.map_err(RdfParseError::Syntax)?);
        }

        if quads.is_empty() {
            return Err(ConfigStoreError::EmptyGraphPayload {
                graph: graph.as_str().to_string(),
            });
        }

        let _writing = self.lock_writes();
        self.apply(Change {
            clear: vec![graph.clone()],
            insert: quads,
            ..Change::default()
        })?;
        self.named_graph_len(graph)
    }

    /// Empty `graph`, returning how many triples were removed. Same two refusals as
    /// [`Self::replace_named_graph`], for the same reasons.
    ///
    /// The count is returned rather than discarded so a caller can tell "removed an ontology that
    /// held 4,102 triples" from "removed a registry record pointing at nothing" -- the second is a
    /// real, reportable condition (see `ConfigGraph::validate_startup`'s invariant 3), not a
    /// successful delete.
    pub fn clear_named_graph(&self, graph: &NamedNode) -> Result<usize, ConfigStoreError> {
        self.reject_non_replaceable_graph(graph)?;
        let _writing = self.lock_writes();
        let removed = self.named_graph_len(graph)?;
        self.apply(Change {
            clear: vec![graph.clone()],
            ..Change::default()
        })?;
        Ok(removed)
    }

    /// How many triples `graph` currently holds. Counted from the store on every call, never
    /// cached and never persisted: a stored copy of a derived fact is a fact that can lie, and
    /// this one would start lying the moment anything wrote the graph outside
    /// [`Self::replace_named_graph`] -- including the raw SPARQL update route
    /// (`contreforts-config-api/src/routes/graph.rs`), which is allowed to.
    pub fn named_graph_len(&self, graph: &NamedNode) -> Result<usize, ConfigStoreError> {
        let mut count = 0usize;
        for quad in self
            .store
            .quads_for_pattern(None, None, None, Some(graph.into()))
        {
            quad?;
            count += 1;
        }
        Ok(count)
    }

    /// The two graphs neither [`Self::replace_named_graph`] nor [`Self::clear_named_graph`] may
    /// ever target, each with its own named error rather than one shared "not allowed": the
    /// reserved product graph is refused because it is build-derived and rebuilt at startup, the
    /// config graph because it is hand-entered and irreplaceable. Collapsing them would tell an
    /// operator which call failed but not which invariant they hit.
    fn reject_non_replaceable_graph(&self, graph: &NamedNode) -> Result<(), ConfigStoreError> {
        if graph.as_str() == PRODUCT_GRAPH {
            return Err(ConfigStoreError::ReservedGraphWrite {
                graph: PRODUCT_GRAPH.to_string(),
            });
        }
        if graph.as_str() == CONFIG_GRAPH {
            return Err(ConfigStoreError::DestructiveReplaceRefused {
                graph: CONFIG_GRAPH.to_string(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Env vars are process-global; serialize the tests in this module that
    /// mutate them, same pattern as `contreforts-core::GraphConfig`'s tests.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn resolve_prefers_explicit_override() {
        let got = resolve_store_path(Some(OsString::from("/tmp/custom-config-store")))
            .expect("an explicit override never touches data-dir resolution");
        assert_eq!(got, "/tmp/custom-config-store");
    }

    #[test]
    fn resolve_treats_empty_override_as_unset() {
        let got = resolve_store_path(Some(OsString::new()))
            .expect("data dir resolves in this test environment");
        assert_eq!(
            got,
            ConfigStoreConfig::per_user_default()
                .expect("data dir resolves in this test environment")
                .to_string_lossy()
        );
    }

    #[test]
    fn resolve_falls_back_to_per_user_default() {
        let got = resolve_store_path(None).expect("data dir resolves in this test environment");
        assert_eq!(
            got,
            ConfigStoreConfig::per_user_default()
                .expect("data dir resolves in this test environment")
                .to_string_lossy()
        );
    }

    #[test]
    fn from_env_is_serialized_smoke_test() {
        // Full env-var behaviour (default/override/empty) is pinned by
        // tests/datadir.rs; this just exercises from_env() under the lock
        // without asserting anything datadir.rs already covers twice.
        let _g = ENV_LOCK.lock().unwrap();
        // SAFETY: serialized via ENV_LOCK.
        unsafe { std::env::remove_var(CONFIG_STORE_PATH_ENV) };
        let cfg =
            ConfigStoreConfig::from_env().expect("data dir resolves in this test environment");
        assert_eq!(
            cfg.config_store_path,
            ConfigStoreConfig::per_user_default()
                .expect("data dir resolves in this test environment")
                .to_string_lossy()
        );
    }

    #[test]
    fn per_user_default_from_none_is_a_named_error_not_a_cwd_fallback() {
        // The owner's ruling: when no OS data directory can be resolved, this
        // must be a named error -- never a silent `./config_store` write into
        // the current working directory. Injected directly (no HOME/
        // XDG_DATA_HOME manipulation) so this doesn't need ENV_LOCK or risk
        // interfering with concurrently running tests that read the real
        // data dir.
        let err = per_user_default_from(None)
            .expect_err("no data dir must be a named error, not a resolved path");
        assert!(matches!(err, ConfigStoreError::NoDataDir));
        let message = err.to_string();
        assert!(
            message.contains("CONFIG_STORE_PATH"),
            "the error {message:?} must tell the operator which env var to set instead"
        );
    }

    #[test]
    fn per_user_default_from_some_joins_the_config_store_leaf() {
        let got = per_user_default_from(Some(PathBuf::from("/home/someone/.local/share")))
            .expect("a present data dir always resolves");
        assert_eq!(
            got,
            PathBuf::from("/home/someone/.local/share/config_store")
        );
    }
}
