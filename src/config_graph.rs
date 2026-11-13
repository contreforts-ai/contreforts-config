//! Configuration graph: persists Company entities and their connector settings
//! in a dedicated named graph (`cfdata:graph/config`) inside `contreforts-config`'s own
//! Oxigraph store.
//!
//! Ported from `contreforts-kg/src/config_graph.rs` (contreforts/contreforts-workspace#58,
//! comment 7904, item D3c): the 11 `*ConnectorConfig` structs and enums, the
//! `ConnectorDescriptor` table and generic engine (`write_connector` and the generic get/list
//! machinery), and the thin per-kind `set_*`/`get_*`/`list_*` wrappers, running against
//! [`crate::ConfigStore`] instead of `contreforts_kg::GraphStore`. `contreforts-kg::config_graph`
//! becomes a re-export shim so its four `ConfigGraph` consumers keep compiling; D8 removes that
//! shim once those consumers resolve their instance from this crate directly.
//!
//! RDF vocabulary used
//! -------------------
//! Company-level (never migrated, see `ConnectorNamespace` below): `core:Company`,
//! `core:slug`, `core:name`, `core:hasConnector`.
//!
//! Every connector's own class and field predicates: minted from that connector's
//! declaration in the injected product graph when one exists (contreforts-kg#21) -- e.g.
//! `forgejo:ForgejoConnector`, `forgejo:label`, `forgejo:instanceUrl`, `forgejo:token` -- or
//! `core:` + the same short names for the ten kinds with no declaration yet
//! (`core:ErpNextConnector`, `core:PennylaneConnector`, `core:GitlabConnector`, ...). See
//! `ConnectorNamespace` for exactly how that choice is made and
//! `contreforts_declaration::connector_validation`'s module docs for the case-1/case-2 policy it
//! implements.
//!
//! IRI patterns
//! ------------
//! Company             : `cfdata:company/{slug}`
//! ERPNext connector   : `cfdata:connector/erpnext/{slug}/{label}` (a singleton at
//!                       `cfdata:connector/erpnext/{slug}` until it became label-scoped;
//!                       `ConfigStore::open` moves such an instance to the label `default`)
//! Pennylane connector : `cfdata:connector/pennylane/{slug}`
//! Forgejo connector   : `cfdata:connector/forgejo/{slug}/{label}`
//! GitLab connector    : `cfdata:connector/gitlab/{slug}/{label}`
//! Group mapping       : `cfdata:mapping/{type}/{slug}/{label}/{group_path}`
//! Imported ontology   : `cfdata:imported-ontology/{label}` (contreforts-workspace#18, new
//!                       requirement 1 -- the *record*; its triples live in the separate named
//!                       graph `crate::IMPORTED_ONTOLOGY_GRAPH_PREFIX` + `{label}`)
//!
//! These *data* IRIs (built by `namespaces::connector_iri`) are untouched by
//! contreforts-kg#21 -- only the *class and predicate* IRIs used at each of those subjects
//! move.

use std::collections::{BTreeMap, BTreeSet};

use oxigraph::io::RdfFormat;
use oxigraph::model::*;
use serde::{Deserialize, Serialize};

use contreforts_core::namespaces::{self, CONFIG_GRAPH, CORE_NS, RDF};
use contreforts_declaration::{
    ConnectorDeclarations, ConnectorIris, ConnectorValidator, SecretBinding, VariantRule,
    WriteIntent,
};

use crate::error::{ConfigGraphError, Result};
use crate::{ConfigStore, IMPORTED_ONTOLOGY_GRAPH_PREFIX};

// ── Public config types ───────────────────────────────────────────────────────

/// Top-level company entity that groups connectors together.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompanyConfig {
    /// URL-safe identifier used in IRIs (e.g. `"acme"`).
    pub slug: String,
    /// Human-readable display name.
    pub name: String,
}

/// Configuration for one ERPNext instance/company pair (multi-instance, label-scoped): an
/// instance URL plus the API key/secret pair ERPNext sends as `Authorization: token key:secret`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErpNextConnectorConfig {
    /// Short label identifying this connector instance (e.g. `"main"`, `"staging"`).
    pub label: String,
    /// The ERPNext *company name* (as stored in ERPNext itself).
    pub company_name: String,
    /// Base URL of the ERPNext instance (e.g. `"https://acme.erpnext.com"`).
    pub url: String,
    pub api_key: String,
    pub api_secret: String,
}

/// Configuration for a Pennylane connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PennylaneConnectorConfig {
    pub token: String,
    /// Override the default Pennylane API base URL (optional).
    pub base_url: Option<String>,
}

/// Configuration for a Forgejo connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoConnectorConfig {
    /// Short label identifying this connector instance (e.g. `"main"`, `"staging"`).
    pub label: String,
    /// Base URL of the Forgejo instance (e.g. `"https://git.example.com"`).
    pub url: String,
    /// Personal access token, sent as `Authorization: token <token>`.
    pub token: String,
}

/// Configuration for a GitLab connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitlabConnectorConfig {
    /// Short label identifying this connector instance (e.g. `"eona"`, `"gitlab-com"`).
    pub label: String,
    /// Base URL of the GitLab instance (e.g. `"https://gitlab.example.com"`).
    pub url: String,
    /// Personal access token, sent as `PRIVATE-TOKEN` header.
    pub token: String,
}

/// Authentication mode for an O365 connector stored in the config graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum O365ConnectorAuth {
    ClientCredentials {
        tenant_id: String,
        client_id: String,
        client_secret: String,
    },
    Delegated {
        access_token: String,
        refresh_token: Option<String>,
    },
}

/// Configuration for a Microsoft 365 calendar connection (multi-instance, label-scoped).
/// Can be linked to a company or a customer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct O365ConnectorConfig {
    pub label: String,
    pub auth: O365ConnectorAuth,
    /// User principal name for app-level access (e.g. `"user@contoso.com"`).
    pub user_principal: Option<String>,
    /// Optional customer slug this connector is scoped to.
    pub customer: Option<String>,
}

/// Authentication mode for a CalDAV connector stored in the config graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CaldavConnectorAuth {
    Basic { username: String, password: String },
    Bearer { token: String },
}

/// Configuration for a CalDAV calendar connection (multi-instance, label-scoped).
/// Can be linked to a company or a customer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaldavConnectorConfig {
    pub label: String,
    /// CalDAV server base URL.
    pub url: String,
    pub auth: CaldavConnectorAuth,
    /// Optional explicit calendar home path.
    pub calendar_home: Option<String>,
    /// Optional customer slug this connector is scoped to.
    pub customer: Option<String>,
}

/// Configuration for a Matrix agent connector (multi-instance, label-scoped).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatrixConnectorConfig {
    /// Short label identifying this connector instance (e.g. `"main"`, `"support"`).
    pub label: String,
    /// Matrix homeserver URL (e.g. `"https://matrix.example.com"`).
    pub homeserver_url: String,
    /// Access token for the bot user.
    pub access_token: String,
    /// Device ID for E2EE (optional).
    pub device_id: Option<String>,
    /// Fully-qualified Matrix user ID of the bot (e.g. `"@bot:example.com"`).
    pub user_id: Option<String>,
}

/// TLS mode for an SMTP connection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SmtpTlsMode {
    None,
    Starttls,
    Tls,
}

/// Configuration for an SMTP agent connector (multi-instance, label-scoped).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmtpConnectorConfig {
    /// Short label identifying this connector instance (e.g. `"main"`, `"noreply"`).
    pub label: String,
    /// SMTP server hostname or IP.
    pub host: String,
    /// SMTP port (typically 25, 465, or 587).
    pub port: u16,
    /// SMTP login username (optional for unauthenticated relay).
    pub username: Option<String>,
    /// SMTP password.
    pub password: Option<String>,
    /// Envelope / header From address (e.g. `"agent@example.com"`).
    pub from_address: String,
    /// TLS mode: `none`, `starttls`, or `tls`.
    pub tls: SmtpTlsMode,
}

/// Configuration for the Stalwart sidecar pair (`itip-handler` + `summary-handler`),
/// multi-instance, label-scoped, optionally narrowed to one customer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StalwartConnectorConfig {
    pub label: String,
    /// JMAP base URL, e.g. `"https://mail.example.com"`.
    pub jmap_base_url: String,
    pub admin_user: String,
    pub admin_pass: String,
    /// HTTP listen port of the sidecars.
    pub listen_port: u16,
    /// Local state dir for the iTIP scheduler.
    pub state_dir: String,
    /// SQLite path for the summary store.
    pub db_path: String,
    /// MTA used for internal deliveries (host + port).
    pub smtp_local_host: String,
    pub smtp_local_port: u16,
    /// Optional Internet relay MTA (host + port).
    pub smtp_relay_host: Option<String>,
    pub smtp_relay_port: u16,
    /// Domain used as the iMIP anchor (From: domain).
    pub imip_anchor_domain: String,
    pub ollama_url: String,
    pub ollama_model: String,
    pub ollama_timeout_secs: u64,
    /// Optional customer slug this connector is scoped to.
    pub customer: Option<String>,
}

/// A flat text mirror of the document corpus, the backend `kb_grep` had none of.
///
/// contreforts/contreforts-kg#10. Four stored fields, matching
/// `contreforts-connector-text-mirror/declaration.ttl` exactly.
///
/// **There is no ACL field here, deliberately.** The mirror is the same content as the corpus in
/// another form, so a root readable outside its perimeter reproduces every restricted document
/// as plain text. The boundary is the filesystem and the one-binary-one-corpus process that
/// reads it — one mirror per perimeter. A field on this struct would look like a boundary and
/// hold nothing, which is worse than its absence.
///
/// A mirror that names no knowledge base belongs to no perimeter at all, which is the one
/// reachable bad state; `validate_startup` refuses it rather than a write path, because the
/// connector and its binding are written in two separate calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextMirrorConnectorConfig {
    pub label: String,
    pub mirror_root: String,
    pub max_documents: u32,
    pub max_excerpts_per_document: u32,
}

/// A CISO Assistant instance (intuitem), the GRC source behind the RSSI assistant.
///
/// contreforts/contreforts-kg#7. The field names match
/// `contreforts-connector-ciso-assistant/declaration.ttl`'s `contreforts:configField`
/// annotations -- `url` and `token` -- so the generated form's payload maps straight onto this
/// struct. `label` carries no annotation there, deliberately: it is identity, not configuration.
///
/// Without this descriptor the declaration alone was **worse than nothing**, measured against a
/// running server: `GET /product-graph/forms/ciso-assistant` served a complete form while
/// `PUT /connector-values/ciso-assistant/main` answered `400 unknown connector kind`. An
/// operator could fill in a connector that could not be saved.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CisoAssistantConnectorConfig {
    pub label: String,
    pub url: String,
    pub token: String,
}

/// Configuration for the Visio generator service (Element Call + Kutt),
/// multi-instance, label-scoped, optionally narrowed to one customer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VisioConnectorConfig {
    pub label: String,
    pub listen_port: u16,
    pub kutt_base_url: String,
    pub kutt_api_key: String,
    pub service_api_key: String,
    pub customer: Option<String>,
}

/// Backend kind for a vector store connector.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VectorStoreKind {
    Pgvector,
    InMemory,
    /// A Chroma collection, read-only — `contreforts-vecdb#7`.
    ///
    /// Carries [`VectorStoreConnectorConfig::url`] (the server root),
    /// [`VectorStoreConnectorConfig::collection`] and
    /// [`VectorStoreConnectorConfig::credential_ref`]. `table`, `dimension` and
    /// `column_type` are pgvector's and mean nothing here: the collection's
    /// geometry is fixed by whoever wrote it, and this backend cannot create
    /// one.
    Chroma,
}

// `VectorStoreColumnType` used to be defined here, byte for byte identical to
// `contreforts_vecdb::VectorStoreColumnType` including the measured HNSW limits. Neither crate
// could see the other, so nothing checked they agreed -- correct one after a new measurement and
// forget the other, and a geometry is accepted when a connector is saved and refused when the
// store is built. It now lives in `contreforts-core::geometry`, which both crates already depend
// on (contreforts-vecdb#45).
//
// Re-exported rather than merely imported: this type is part of this crate's public surface and
// `contreforts-config-api` names it through here.
pub use contreforts_core::VectorStoreColumnType;

fn parse_vector_store_column_type(raw: Option<&str>) -> VectorStoreColumnType {
    match raw {
        Some("halfvec") => VectorStoreColumnType::Halfvec,
        Some("bit") => VectorStoreColumnType::Bit,
        // Anything else — including absent — is `vector`. Deliberately
        // reproducing today's *behaviour* rather than today's intent
        // (contreforts-kg#8): a graph written before this field existed
        // describes a `vector(1536)` table, whatever it was meant to describe.
        _ => VectorStoreColumnType::Vector,
    }
}

/// Configuration for a vector store connector (multi-instance, label-scoped).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VectorStoreConnectorConfig {
    pub label: String,
    pub kind: VectorStoreKind,
    /// Where the store is: the PostgreSQL URL when `kind=Pgvector`, the Chroma
    /// server root when `kind=Chroma`. Ignored for `InMemory`. Required for
    /// both of the others, and checked at write time.
    pub url: Option<String>,
    /// Optional table name (Pgvector only; default "rag_chunks").
    pub table: Option<String>,
    /// The Chroma collection to read (Chroma only). Required there, and
    /// checked at write time.
    ///
    /// **Its own field rather than a reuse of `table`**, which is
    /// `contreforts-kg#9`'s decision and the right one. A collection is not a
    /// table: `table` is interpolated into SQL and is therefore held to a plain
    /// SQL identifier (`contreforts-vecdb#18`), where a collection name allows
    /// hyphens and is bounded at 63 characters and is interpolated into
    /// nothing. One field carrying two validation regimes means tightening it
    /// for one backend silently narrows the other — and a field whose meaning
    /// depends on a sibling enum is what gets mis-set in a generated form.
    ///
    /// `contreforts-vecdb`'s `VectorStoreSpec` now agrees, having first tried
    /// the reuse: it carries `collection` beside `table` for these reasons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    /// **The name of the secret to inject, never the secret.** Chroma only.
    ///
    /// `contreforts-vecdb#8` settled this: `StoreCredentials` is resolved by
    /// the process at startup and never read from the configuration graph,
    /// because the graph is queryable, dumpable and backed up. What the graph
    /// may hold is a *lookup key* — which environment variable the process
    /// should read the token out of. `traktion-cli bootstrap` is the
    /// precedent.
    ///
    /// So this field is **not** `contreforts:secret` and is deliberately read
    /// back like any other field: it carries nothing worth eliding, and eliding
    /// it would stop an operator seeing which variable a store is waiting on.
    /// That is the whole difference between this and
    /// [`VectorStoreConnectorConfig::admin_url`], which is a credential and is
    /// write-only.
    ///
    /// Held to the shape of an environment variable name at write time — see
    /// `validate_vector_store_credential_ref`, including why that is a guard
    /// and not merely a format check.
    ///
    /// `None` means the collection is reachable without a token. On the
    /// restricted collections that is wrong and the connection fails closed:
    /// `build_vector_store` refuses to reach a store unauthenticated when the
    /// caller declared credentials, and here the absence simply means none were
    /// declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<String>,
    /// Embedding dimension. Load-bearing since contreforts-kg#8: validated
    /// against `column_type` when this connector is written, so an unindexable
    /// pair is refused at save time rather than surfacing months later as "the
    /// assistant got slow" when a query silently became a sequential scan.
    pub dimension: u32,
    /// The pgvector column type holding the embedding (contreforts-kg#8).
    ///
    /// `#[serde(default)]` is `Vector`, which reproduces today's behaviour for
    /// any configuration graph written before this field existed — such a graph
    /// describes a `vector(1536)` table. That is deliberately today's behaviour
    /// and not today's *intent*: a store meant to be `halfvec` was still
    /// created as `vector`, and guessing otherwise would silently reinterpret
    /// stored data.
    #[serde(default)]
    pub column_type: VectorStoreColumnType,
    /// PostgreSQL URL with **DDL rights**, used only to provision the backing
    /// table (contreforts/contreforts-workspace#4). Distinct from `url`, which
    /// runs as a restricted role by design (contreforts-vecdb#13): if schema
    /// creation used the query credentials, the read-only model would be
    /// decorative.
    ///
    /// **Secret, and write-only.** `get_vector_store_connector` and
    /// `list_vector_store_connectors` deliberately do **not** read it back —
    /// absent from responses rather than redacted in them. See
    /// `admin_url_is_write_only` for the test that pins it.
    ///
    /// `None` means this store cannot be provisioned through the API, which is
    /// a reportable state rather than an error. The accepted trade recorded on
    /// contreforts/contreforts-workspace#4: storing a DDL credential here makes
    /// config-graph write access a path to arbitrary DDL, taken deliberately
    /// over having an operator run emitted SQL by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_url: Option<String>,
}

/// Refuse a (column type, dimension) pair no HNSW index can be built on.
///
/// The failure being prevented is not a wrong answer — it is a query that
/// silently becomes a sequential scan, noticed months later as "the assistant
/// got slow" (contreforts-vecdb#6, contreforts-kg#8). Checked when the connector
/// is *saved*, because that is the moment an operator is present to be told.
///
/// `InMemory` stores have no pgvector column, so the pair is not theirs to
/// satisfy and is not checked.
/// Refuse a Chroma store that cannot be built from what was stored.
///
/// `contreforts-kg#9`'s last bullet: *"a `Chroma` connector without a
/// collection is refused when saved, not diagnosed at first query"*. The two
/// moments are not equivalent — at save time there is an operator present to be
/// told, and at query time there is an assistant returning nothing.
///
/// Both fields are checked because `contreforts-vecdb::build_vector_store`
/// requires both, and a stored connector that cannot be built is a connector
/// that reads as configured and is not.
fn validate_chroma_fields(config: &VectorStoreConnectorConfig) -> Result<()> {
    let missing = |what: &str, why: &str| {
        Err(ConfigGraphError::ConnectorValidation(format!(
            "vector store '{}': a chroma store requires {what} -- {why}",
            config.label
        )))
    };
    if config.url.as_deref().unwrap_or("").trim().is_empty() {
        return missing(
            "a url",
            "it is the Chroma server root, e.g. https://kb.example:8000",
        );
    }
    if config.collection.as_deref().unwrap_or("").trim().is_empty() {
        return missing(
            "a collection",
            "a server holds many and none of them is a default worth guessing. It is a \
             field of its own and not `table`, which is the pgvector table name",
        );
    }
    validate_vector_store_credential_ref(config)
}

/// Refuse a `credential_ref` that is not the shape of an environment variable
/// name.
///
/// **This is a guard, not a format check.** The field exists so the graph holds
/// the *name* of a secret and never the secret — `contreforts-vecdb#8`, because
/// the configuration graph is queryable, dumpable and backed up. Nothing can
/// prove a given string is not a token, but requiring `[A-Z_][A-Z0-9_]*`
/// excludes the shapes a pasted credential actually takes: lowercase hex, mixed
/// case, base64 with `+`, `/` and `=`, and anything containing a `-` or a `.`.
/// An operator who pastes the token instead of the variable name is told so
/// immediately, which is the failure worth catching — the value would otherwise
/// sit in the graph indefinitely, looking like configuration.
///
/// It is also the *only* shape that resolves today: an environment variable is
/// what the process reads at startup. Accepting a secret-store path would store
/// a reference nothing looks up, which reads as configured and is not — the
/// same failure this function exists to prevent, one layer along. Widen the
/// rule deliberately when a secret store arrives, rather than pre-emptively.
fn validate_vector_store_credential_ref(config: &VectorStoreConnectorConfig) -> Result<()> {
    let Some(reference) = config.credential_ref.as_deref() else {
        return Ok(());
    };
    let plausible = {
        let mut chars = reference.chars();
        chars
            .next()
            .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
            && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    };
    if plausible {
        return Ok(());
    }
    Err(ConfigGraphError::ConnectorValidation(format!(
        "vector store '{}': credential_ref {reference:?} is not the name of an environment \
         variable (`[A-Z_][A-Z0-9_]*`). This field holds the NAME of the secret to inject, \
         never the secret itself -- the configuration graph is queryable, dumpable and \
         backed up (contreforts-vecdb#8). If you pasted the token, put it in the process's \
         environment and name the variable here instead.",
        config.label
    )))
}

fn validate_vector_store_geometry(config: &VectorStoreConnectorConfig) -> Result<()> {
    if config.kind != VectorStoreKind::Pgvector {
        return Ok(());
    }
    if config.dimension == 0 {
        return Err(ConfigGraphError::ConnectorValidation(format!(
            "vector store '{}': dimension must be greater than 0",
            config.label
        )));
    }
    let max = config.column_type.max_indexable_dimension();
    if config.dimension > max {
        return Err(ConfigGraphError::ConnectorValidation(format!(
            "vector store '{}': {}({}) cannot be indexed -- HNSW builds up to {} dimensions for \
             '{}' (measured against pgvector 0.8.5 on PostgreSQL 16). Use a column type that \
             reaches this dimension, or reduce the dimension; leaving it would not give wrong \
             answers, it would silently make every query a sequential scan",
            config.label,
            config.column_type.as_str(),
            config.dimension,
            max,
            config.column_type.as_str(),
        )));
    }
    Ok(())
}

/// Binding of a named graph IRI to a vector store, identified by label within a company.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeBaseConfig {
    pub label: String,
    /// Which [`KgInstanceConfig`] this KB's data belongs to, by **label** -- the association D5's
    /// guard needs before "points into another instance's data" is a checkable property
    /// (contreforts-workspace#58, comment 7969). `Option`, not required: every `KnowledgeBaseConfig`
    /// stored before this field existed has no association either, and this type is deserialized
    /// straight off JSON request bodies elsewhere in the workspace, so a required field would
    /// silently break that contract too.
    ///
    /// Resolution is explicit, never a silent pick, applied by [`ConfigGraph::set_knowledge_base`]:
    /// - `Some(label)` must name an already-registered [`KgInstanceConfig`], or the write is
    ///   rejected -- there is nothing for the prefix guard to check a dangling reference against.
    /// - `None` resolves to the sole registered instance when **exactly one** exists (every
    ///   deployment that has adopted per-instance identity so far).
    /// - `None` with **more than one** registered instance is a named error (see
    ///   [`crate::error::ConfigGraphError::kg_instance_ambiguous`]), not a guess -- silently
    ///   picking one would reintroduce exactly the "absence presenting as success" failure this
    ///   epic keeps paying for.
    /// - `None` with **zero** registered instances is accepted as "no association yet": nothing is
    ///   registered for this KB to belong to, so the prefix guard has nothing to check and simply
    ///   does not apply, preserving every caller that predates KG instances entirely (e.g.
    ///   `contreforts-config-api`'s knowledge-base routes, which have never registered one).
    ///
    /// `get_knowledge_base`/`list_knowledge_bases` return the *resolved* label that was actually
    /// stored, never the `None` that may have been passed in to get there.
    pub kg_instance_label: Option<String>,
    /// Named graph IRI in Oxigraph (e.g. "http://example.org/code-graph").
    /// `None` means "default graph".
    pub graph: Option<String>,
    /// Label of the VectorStore connector to write into.
    pub vector_store_label: String,
}

/// Identity of one `contreforts-kg` data instance (contreforts/contreforts-workspace#58 D4;
/// #18 Q2): a **label** plus an **independently-assigned IRI prefix** -- the prefix is never
/// derived from the label, so renaming an instance (`ConfigGraph::rename_kg_instance`) never
/// rewrites a single subject IRI that instance's entity data was built from. Global, not
/// company-scoped (ruling 2 on contreforts-workspace#58): one instance holds many companies'
/// data, so scoping it per-company would invert that containment.
///
/// Both `label` and `iri_prefix` are enforced unique across all registered instances by
/// `ConfigGraph::set_kg_instance` (ruling 1 on contreforts-workspace#58) -- a shared label
/// would make Q5's "resolve by label, with a default" ambiguous, and a shared prefix would
/// silently merge two instances' entity data into one IRI space.
///
/// `datadir` (contreforts-workspace#58 D8, part 1) is where `GraphStore::open_for_instance`
/// (`contreforts-kg`) actually opens this instance's on-disk store -- also enforced unique by
/// `set_kg_instance`, since two instances sharing a datadir would interleave their writes into
/// one physical store, silently corrupting both.
///
/// `Option`, not required, and deliberately so: a strict join on this field in
/// `list_kg_instances`/`get_kg_instance` would make any instance record written before this
/// field existed silently vanish from every listing -- exactly the "absence presenting as
/// success" failure this epic keeps paying for, and in this case one with a security
/// consequence, since D7's SPARQL update guard depends on `list_kg_instances` to know which
/// graphs are protected. So every registered instance is always returned, `datadir` included or
/// not; `None` is never fabricated into some default path (that would be the `./config_store`
/// silent fallback D2 removed, one layer up) -- `contreforts_kg::GraphStore::open_for_instance`
/// refuses outright, with a named error, when asked to open an instance whose `datadir` is
/// `None`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KgInstanceConfig {
    pub label: String,
    pub iri_prefix: String,
    pub datadir: Option<String>,
}

/// One ontology an operator has imported into the config store (contreforts-workspace#18, new
/// requirement 1; #19 D2 -- "config can import ontologies, so an operator can bring in a
/// third-party or in-house vocabulary as an alignment target").
///
/// `graph` is derived from `label` by [`imported_ontology_graph_iri`] and is stored on the record
/// anyway, rather than recomputed on read. That is deliberate and is the *opposite* choice from
/// `triple_count` below, for a reason worth stating: the graph IRI is the address of durable data,
/// so if the derivation rule ever changed, a recomputing reader would silently stop finding
/// ontologies imported under the old rule -- the stored copy is what makes such a change
/// detectable ([`ConfigGraph::validate_startup`]'s invariant 3a) instead of invisible.
///
/// `triple_count` is the exact reverse: it is **never persisted**, and is counted from the store
/// on every read. Persisting it would create a fact that can drift -- the raw SPARQL update route
/// is allowed to write an ontology graph -- and a stored count that disagrees with the graph is
/// worse than no count, because it reports health while examining nothing. The rejected
/// alternative (persist it, then constrain the raw route to protect it) was declined: it buys a
/// cached integer at the price of a second guard to keep it honest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportedOntologyConfig {
    pub label: String,
    pub graph: String,
    /// Where the operator says this vocabulary came from (a URL, a filename, a purchase order).
    /// Provenance only -- nothing in this crate ever dereferences it. `contreforts-config` has no
    /// HTTP client and deliberately gains none here: fetching an ontology is the caller's job, so
    /// an import can never depend on the network being up at startup.
    pub source_uri: Option<String>,
    /// Counted live on every read; see this struct's doc comment for why it is not stored.
    pub triple_count: usize,
}

/// The RDF syntaxes [`ConfigGraph::import_ontology`] accepts.
///
/// Triple-only formats, on purpose. A dataset format (TriG, N-Quads) can name graphs of its own,
/// and an import must land in exactly one graph -- the one the guard checked. There is also **no
/// format sniffing**: guessing wrong on a vocabulary an operator paid for and cannot re-derive is
/// precisely the class of silent failure this issue was filed about, so the caller states the
/// format and a mismatch surfaces as [`crate::ConfigStoreError::RdfParse`] or
/// [`crate::ConfigStoreError::EmptyGraphPayload`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OntologyFormat {
    Turtle,
    NTriples,
    /// Third-party vocabularies are still routinely published as RDF/XML; refusing it would push
    /// operators into converting files by hand before importing them.
    RdfXml,
}

impl OntologyFormat {
    fn rdf_format(self) -> RdfFormat {
        match self {
            Self::Turtle => RdfFormat::Turtle,
            Self::NTriples => RdfFormat::NTriples,
            Self::RdfXml => RdfFormat::RdfXml,
        }
    }
}

/// Outcome of [`ConfigGraph::lookup_kg_instance`], the shared three-way branching
/// (contreforts-workspace#58 D8, part 1; #18 Q5) behind both
/// [`ConfigGraph::resolve_kg_instance_label`] and [`ConfigGraph::discover_kg_instance`]. Kept
/// deliberately private and un-annotated with any caller's own wording -- see
/// `lookup_kg_instance`'s own doc comment for why each caller decides its own error text and its
/// own zero-registered-instances behaviour on top of this.
enum InstanceLookup {
    /// A label resolved to a registered instance (whether given explicitly, or the sole instance
    /// registered when none was given).
    Found(KgInstanceConfig),
    /// A given label named no registered instance.
    NotRegistered,
    /// No label was given, and zero instances are registered.
    NoneRegistered,
    /// No label was given, and more than one instance is registered; carries the count.
    Ambiguous(usize),
}

/// Reference to one of the existing channel connectors.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelRef {
    /// "matrix" | "smtp" | "o365" | "caldav"
    pub kind: String,
    pub label: String,
}

/// Configuration for an Agent that binds a KnowledgeBase to one or more channels.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    pub label: String,
    pub display_name: Option<String>,
    /// Label of the KnowledgeBase this agent uses.
    pub knowledge_base_label: String,
    pub channels: Vec<ChannelRef>,
}

/// A SPARQL template with placeholders for semantic RAG.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SparqlTemplateConfig {
    pub label: String,
    /// Human-readable description for the LLM.
    pub description: String,
    /// SPARQL pattern with {{placeholders}}.
    pub pattern: String,
}

/// Typed union of all supported connector configurations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConnectorConfig {
    #[serde(rename = "erpnext")]
    ErpNext(ErpNextConnectorConfig),
    Pennylane(PennylaneConnectorConfig),
    Forgejo(ForgejoConnectorConfig),
    Gitlab(GitlabConnectorConfig),
    O365(O365ConnectorConfig),
    Caldav(CaldavConnectorConfig),
    Matrix(MatrixConnectorConfig),
    Smtp(SmtpConnectorConfig),
    VectorStore(VectorStoreConnectorConfig),
    Stalwart(StalwartConnectorConfig),
    Visio(VisioConnectorConfig),
    #[serde(rename = "ciso-assistant")]
    CisoAssistant(CisoAssistantConnectorConfig),
    #[serde(rename = "text-mirror")]
    TextMirror(TextMirrorConnectorConfig),
}

impl ConnectorConfig {
    pub fn connector_type(&self) -> &str {
        match self {
            Self::ErpNext(_) => "erpnext",
            Self::Pennylane(_) => "pennylane",
            Self::Forgejo(_) => "forgejo",
            Self::Gitlab(_) => "gitlab",
            Self::O365(_) => "o365",
            Self::Caldav(_) => "caldav",
            Self::Matrix(_) => "matrix",
            Self::Smtp(_) => "smtp",
            Self::VectorStore(_) => "vector_store",
            Self::Stalwart(_) => "stalwart",
            Self::Visio(_) => "visio",
            Self::CisoAssistant(_) => "ciso-assistant",
            Self::TextMirror(_) => "text-mirror",
        }
    }

    /// For multi-instance connectors, returns the label.
    pub fn label(&self) -> Option<&str> {
        match self {
            Self::ErpNext(c) => Some(&c.label),
            Self::Forgejo(c) => Some(&c.label),
            Self::Gitlab(c) => Some(&c.label),
            Self::O365(c) => Some(&c.label),
            Self::Caldav(c) => Some(&c.label),
            Self::Matrix(c) => Some(&c.label),
            Self::Smtp(c) => Some(&c.label),
            Self::VectorStore(c) => Some(&c.label),
            Self::Stalwart(c) => Some(&c.label),
            Self::Visio(c) => Some(&c.label),
            _ => None,
        }
    }

    /// Optional customer slug this connector is scoped to.
    pub fn customer(&self) -> Option<&str> {
        match self {
            Self::O365(c) => c.customer.as_deref(),
            Self::Caldav(c) => c.customer.as_deref(),
            Self::Stalwart(c) => c.customer.as_deref(),
            Self::Visio(c) => c.customer.as_deref(),
            _ => None,
        }
    }

    /// Logical category for display grouping.
    pub fn category(&self) -> &str {
        match self {
            Self::ErpNext(_) => "erp",
            Self::Pennylane(_) => "accounting",
            Self::Forgejo(_) | Self::Gitlab(_) => "git-forge",
            Self::O365(_) | Self::Caldav(_) => "calendar",
            Self::Matrix(_) | Self::Smtp(_) => "agent",
            Self::VectorStore(_) => "vector",
            Self::Stalwart(_) => "sidecar",
            Self::Visio(_) => "sidecar",
            Self::CisoAssistant(_) => "grc",
            Self::TextMirror(_) => "corpus",
        }
    }
}

// ── ConnectorDescriptor ───────────────────────────────────────────────────────
//
// Every connector kind writes/reads through the same three shapes:
//   set:  require_company → remove_subject_from_named_graph → write_type → N× write_literal
//         → link `core:hasConnector`.
//   get:  one SPARQL query per connector node — required fields as a plain graph pattern,
//         optional fields each in their own `OPTIONAL { }` — read back into a `BTreeMap`.
//   list: enumerate the labels of a company's connectors of one type, then `get` each.
//
// `ConnectorDescriptor` names the two facts that differ per kind and never change once
// chosen: the `kind` string threaded through `namespaces::connector_iri`, and the short
// class name under `CORE_NS`. Per-call field lists (which predicates, which values, which
// are required) stay at the call site in each thin `set_*`/`get_*`/`list_*` wrapper, because
// that is exactly where the per-kind Rust struct shape — including the two auth enums that
// pick a different predicate set per variant — already lives; duplicating it into a second,
// parallel static table would not remove any of the duplication this issue exists to remove.

/// Static shape of one connector kind, shared by the write and read paths so the class name
/// and IRI `kind` cannot drift between `set_*`, `get_*` and `list_*` for the same connector.
struct ConnectorDescriptor {
    /// Connector kind as used in `namespaces::connector_iri` and IRIs (e.g. `"forgejo"`).
    kind: &'static str,
    /// Short class name under `CORE_NS` (e.g. `"ForgejoConnector"`).
    type_name: &'static str,
    /// `true` for the two-segment (no-label) IRI shape; `false` for the three-segment,
    /// label-scoped shape. Must match `namespaces::connector_iri`'s own asymmetry exactly —
    /// giving a singleton a label, or vice versa, changes a stored IRI.
    singleton: bool,
}

/// `singleton: false` -- a company may hold several ERPNext instances, each an instance URL with
/// its own API key/secret pair. It was `true` until the erpnext-labelled change; see
/// `crate::migration::relabel_singleton_erpnext_connectors` for what happens to an instance stored
/// at the old two-segment IRI.
const ERPNEXT: ConnectorDescriptor = ConnectorDescriptor {
    kind: "erpnext",
    type_name: "ErpNextConnector",
    singleton: false,
};
const PENNYLANE: ConnectorDescriptor = ConnectorDescriptor {
    kind: "pennylane",
    type_name: "PennylaneConnector",
    singleton: true,
};
const FORGEJO: ConnectorDescriptor = ConnectorDescriptor {
    kind: "forgejo",
    type_name: "ForgejoConnector",
    singleton: false,
};
const GITLAB: ConnectorDescriptor = ConnectorDescriptor {
    kind: "gitlab",
    type_name: "GitlabConnector",
    singleton: false,
};
const O365: ConnectorDescriptor = ConnectorDescriptor {
    kind: "o365",
    type_name: "O365Connector",
    singleton: false,
};
const CALDAV: ConnectorDescriptor = ConnectorDescriptor {
    kind: "caldav",
    type_name: "CaldavConnector",
    singleton: false,
};
const MATRIX: ConnectorDescriptor = ConnectorDescriptor {
    kind: "matrix",
    type_name: "MatrixConnector",
    singleton: false,
};
const SMTP: ConnectorDescriptor = ConnectorDescriptor {
    kind: "smtp",
    type_name: "SmtpConnector",
    singleton: false,
};
const VECTOR_STORE: ConnectorDescriptor = ConnectorDescriptor {
    kind: "vector_store",
    type_name: "VectorStoreConnector",
    singleton: false,
};
const STALWART: ConnectorDescriptor = ConnectorDescriptor {
    kind: "stalwart",
    type_name: "StalwartConnector",
    singleton: false,
};
const VISIO: ConnectorDescriptor = ConnectorDescriptor {
    kind: "visio",
    type_name: "VisioConnector",
    singleton: false,
};
/// contreforts/contreforts-kg#7. `singleton: false` -- a company may hold more than one CISO
/// Assistant instance, and the declaration's required `label` field says so too.
const CISO_ASSISTANT: ConnectorDescriptor = ConnectorDescriptor {
    kind: "ciso-assistant",
    type_name: "CisoAssistantConnector",
    singleton: false,
};
/// contreforts/contreforts-kg#10. `singleton: false` -- one mirror per perimeter is the ACL
/// model, so a company holding several perimeters holds several mirrors.
const TEXT_MIRROR: ConnectorDescriptor = ConnectorDescriptor {
    kind: "text-mirror",
    type_name: "TextMirrorConnector",
    singleton: false,
};

/// All thirteen connector kinds, used by `remove_connector` to resolve a `connector_type`
/// string to its descriptor without a per-kind match arm.
const ALL_CONNECTOR_DESCRIPTORS: &[ConnectorDescriptor] = &[
    ERPNEXT,
    PENNYLANE,
    FORGEJO,
    GITLAB,
    O365,
    CALDAV,
    MATRIX,
    SMTP,
    VECTOR_STORE,
    STALWART,
    VISIO,
    CISO_ASSISTANT,
    TEXT_MIRROR,
];

/// Connector kinds a host registered at start-up ([`register_connector_kind`]), next to
/// `ALL_CONNECTOR_DESCRIPTORS`. Each entry is leaked once, on first registration, so the rest of
/// this module can keep handing out `&'static ConnectorDescriptor`s.
static REGISTERED_DESCRIPTORS: std::sync::RwLock<Vec<&'static ConnectorDescriptor>> =
    std::sync::RwLock::new(Vec::new());

/// The built-in descriptors followed by the host-registered ones.
fn connector_descriptors() -> Vec<&'static ConnectorDescriptor> {
    let registered = REGISTERED_DESCRIPTORS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    ALL_CONNECTOR_DESCRIPTORS
        .iter()
        .chain(registered.iter().copied())
        .collect()
}

/// Register a connector kind this crate does not know, so a host can store instances of a kind
/// it declares itself (its own `declaration.ttl` in the product graph) through the declared
/// routes: [`ConfigGraph::get_declared_connector`], [`ConfigGraph::set_declared_connector`],
/// [`ConfigGraph::list_declared_connector_labels`] and [`ConfigGraph::remove_connector`].
///
/// Call it at start-up, before building the `ConnectorValidator` (which takes
/// [`all_connector_kinds`]). `type_name` is the local name of the declaration's
/// `sh:targetClass`. `singleton` must match the declaration: `true` when it declares no `label`
/// property, which also fixes the instance's IRI shape.
///
/// Registering the same `(kind, type_name, singleton)` twice is a no-op. Re-registering a kind
/// with another shape, or one that collides with a built-in kind, is an error.
pub fn register_connector_kind(
    kind: &str,
    type_name: &str,
    singleton: bool,
) -> std::result::Result<(), ConfigGraphError> {
    let valid_kind = !kind.is_empty()
        && kind
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    let valid_type = !type_name.is_empty() && type_name.bytes().all(|b| b.is_ascii_alphanumeric());
    if !valid_kind || !valid_type {
        return Err(ConfigGraphError::InvalidIri(format!(
            "invalid connector kind registration ({kind:?}, {type_name:?}): the kind is \
             [a-z0-9_-]+ and the type name [A-Za-z0-9]+"
        )));
    }
    let mut registered = REGISTERED_DESCRIPTORS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let existing = ALL_CONNECTOR_DESCRIPTORS
        .iter()
        .chain(registered.iter().copied())
        .find(|d| d.kind == kind);
    if let Some(d) = existing {
        return if d.type_name == type_name
            && d.singleton == singleton
            && !ALL_CONNECTOR_DESCRIPTORS.iter().any(|b| b.kind == kind)
        {
            Ok(())
        } else {
            Err(ConfigGraphError::InvalidIri(format!(
                "connector kind '{kind}' is already known with another shape"
            )))
        };
    }
    registered.push(Box::leak(Box::new(ConnectorDescriptor {
        kind: Box::leak(kind.to_string().into_boxed_str()),
        type_name: Box::leak(type_name.to_string().into_boxed_str()),
        singleton,
    })));
    Ok(())
}

/// Every connector kind's `(kind, type_name)` pair, read off `ALL_CONNECTOR_DESCRIPTORS` --
/// the same single source of truth `write_connector` and `remove_connector` already use --
/// rather than a second, parallel list. `ConnectorValidator::new` (contreforts-kg#19) takes
/// this to compute which kinds have no declared shape, independent of any write ever
/// happening (e.g. at process startup, before the first request).
pub fn all_connector_kinds() -> Vec<(&'static str, &'static str)> {
    connector_descriptors()
        .into_iter()
        .map(|d| (d.kind, d.type_name))
        .collect()
}

// ── ConnectorNamespace ────────────────────────────────────────────────────────
//
// contreforts-kg#21: which namespace one connector kind's class and field predicates live in.
// `ConnectorDeclarations::connector_iris` (case 1/case 2, see `connector_validation`'s module
// docs) is the only place this is decided; `write_connector` and every `get_*`/`list_*` read
// helper resolve it through the same `ConfigGraph::connector_namespace` call, so a connector's
// stored IRIs and the IRIs a read query looks for can never diverge, and a write can never mix
// the two.
//
// contreforts-kg#23: resolution reads `self.declarations` only, never `self.validator` --
// namespace and SHACL write-validation policy are independent facts on `ConfigGraph`, and a
// caller that turns validation off (or never wires a `ConnectorValidator` at all) still gets
// the same namespace a validating caller with the same declarations would.

/// One connector kind's resolved class/field-predicate source, for one `write_connector` or
/// read call.
enum ConnectorNamespace<'a> {
    /// Case 1: `descriptor.kind` has a declaration among `self.declarations`.
    Declared(&'a ConnectorIris),
    /// Case 2: no declaration -- either these are `ConnectorDeclarations::none()` (nothing was
    /// ever injected, so nothing can be known), or real declarations were supplied but have no
    /// shape for this kind. Both mean the same thing here: the honest, unmigrated `CORE_NS`
    /// state, not a fallback to hide -- see this module's top-level doc comment and
    /// `connector_validation`'s.
    Core,
}

impl<'a> ConnectorNamespace<'a> {
    /// The full `rdf:type` class IRI to write/query for `descriptor`.
    fn class_iri(&self, descriptor: &ConnectorDescriptor) -> String {
        match self {
            Self::Declared(iris) => iris.class_iri.clone(),
            Self::Core => format!("{CORE_NS}{}", descriptor.type_name),
        }
    }

    /// The full predicate IRI for one short field name (e.g. `"instanceUrl"`).
    ///
    /// `Err` only in case 1 when the declaration covers this connector's class but has no
    /// `sh:path` for this particular field: falling back to `CORE_NS` for just that one field
    /// would silently produce exactly the mixed-namespace state contreforts-kg#21 forbids (a
    /// connector whose class is `forgejo:ForgejoConnector` but some field is `core:something`),
    /// so an incomplete declaration must fail loudly instead. See
    /// `declaration_missing_one_fields_sh_path_refuses_the_write_instead_of_mixing_namespaces`
    /// for the regression test covering exactly this case (a declared class whose declaration
    /// omits one field's `sh:path`).
    fn field_iri(&self, predicate: &str) -> Result<String> {
        match self {
            Self::Declared(iris) => iris.field_iris.get(predicate).cloned().ok_or_else(|| {
                ConfigGraphError::ConnectorValidation(format!(
                    "connector's declaration targets a class but has no sh:path for field \
                     '{predicate}' -- refusing to mix its namespace with core: (contreforts-kg#21)"
                ))
            }),
            Self::Core => Ok(format!("{CORE_NS}{predicate}")),
        }
    }

    /// The full `sh:datatype` IRI declared for one short field name, or `None` when there is
    /// none to use -- either this is `Core` (case 2: `write_connector` keeps writing a plain
    /// literal, unchanged, contreforts-kg#25), or it is `Declared` but that particular field's
    /// property shape has no `sh:datatype` constraint (also a plain literal, per the "declared
    /// field with no `sh:datatype` is stored as a plain literal, unchanged" requirement).
    /// Never an error: an absent datatype is a legitimate declaration, not a defect the way an
    /// absent `sh:path` is in `field_iri` above.
    fn field_datatype(&self, predicate: &str) -> Option<&'a str> {
        match self {
            Self::Declared(iris) => iris.field_datatypes.get(predicate).map(String::as_str),
            Self::Core => None,
        }
    }
}

/// Parses one field's lexical value (straight off `fetch_connector`, which already reduces
/// every literal to `Literal::value()` regardless of datatype) as `T`, the read-side half of
/// contreforts-kg#25: "for declared kinds, a stored literal that does not match its declared
/// datatype must be an error, not a default." `ns` is the connector's resolved namespace, the
/// same one `fetch_connector` used to build the query this value came from -- reusing it
/// (rather than re-deriving "declared or not" here) means read and write can never disagree
/// about which kinds are case 1 vs. case 2.
///
/// Case 2 (`ns` is `Core`, i.e. an undeclared kind) keeps today's exact behaviour: a bad or
/// missing value silently becomes `default`, the pre-existing `.parse().ok().unwrap_or(_)`
/// this replaces. Case 1 (`ns` is `Declared`) turns that same parse failure into `Err` instead
/// -- see `declared_kind_read_errors_on_a_mismatched_literal_instead_of_silently_defaulting`
/// for the regression test that exercises this with a synthetic `xsd:integer` declaration (no
/// real declaration has a numeric field yet).
///
/// Only called for fields that are `required: true` in their `fetch_connector` call, so `raw`
/// being `None` here would mean `fetch_connector` matched a row without the predicate its own
/// query required -- structurally unreachable, but `default` is still the safe answer rather
/// than a panic.
fn parse_declared_field<T: std::str::FromStr>(
    ns: &ConnectorNamespace,
    field: &str,
    raw: Option<&String>,
    default: T,
) -> Result<T> {
    let Some(raw) = raw else {
        return Ok(default);
    };
    match raw.parse::<T>() {
        Ok(v) => Ok(v),
        Err(_) => match ns {
            ConnectorNamespace::Declared(_) => {
                Err(ConfigGraphError::DeclaredFieldMismatch(format!(
                    "connector field '{field}' has value {raw:?} that does not match its \
                     declared datatype (contreforts-kg#25)"
                )))
            }
            ConnectorNamespace::Core => Ok(default),
        },
    }
}

// ── Store helpers ─────────────────────────────────────────────────────────────
//
// `contreforts-config`'s measured surface (contreforts-workspace#58, comment 7904) adds exactly
// three primitives to `ConfigStore`: `select`, `inner`, `remove_quad`. Every other write this
// engine performed through `contreforts_kg::GraphStore`'s convenience helpers
// (`insert_in_named_graph`, `remove_subject_from_named_graph`) is reimplemented here, in terms
// of those three primitives only, rather than growing `ConfigStore`'s own public surface with
// methods nothing outside this module needs (ruling 4: no `ConfigStore::in_memory()`, and by the
// same logic, no speculative `ConfigStore` convenience methods either).

fn insert_in_named_graph(
    store: &ConfigStore,
    subject: &NamedNode,
    predicate: &NamedNode,
    object: &Term,
    graph: &NamedNode,
    persist: bool,
) -> Result<()> {
    store.inner().insert(&Quad::new(
        subject.clone(),
        predicate.clone(),
        object.clone(),
        GraphName::NamedNode(graph.clone()),
    ))?;
    if persist {
        store.persist_graph(graph)?;
    }
    Ok(())
}

/// IRI for a KG instance's own definition record (contreforts-workspace#58 D4), scoped by its
/// **label**. A plain, hand-entered config-graph IRI -- rooted at the fixed `DATA_NS`, like
/// `namespaces::company_iri` and friends -- never one of the entity/instance-data IRIs an
/// instance's own assigned prefix re-derives (comment 7936's table). Not exported: nothing
/// outside this module needs a KG instance's own subject IRI, only the `iri_prefix` field its
/// record carries (consumed by `contreforts_kg::namespaces::InstanceNamespace`).
fn kg_instance_iri(label: &str) -> String {
    format!(
        "{}kg-instance/{}",
        namespaces::DATA_NS,
        urlencoding::encode(label)
    )
}

/// IRI for an imported ontology's own **definition record**, scoped by label
/// (contreforts-workspace#18, new requirement 1). A plain, hand-entered config-graph IRI rooted at
/// the fixed `DATA_NS`, exactly like [`kg_instance_iri`] and for the same reason
/// (`tests/config_iri_invariance.rs`): the record is entered by an operator and is not
/// re-derivable by any sync, so it must never be re-prefixed by an instance's assigned prefix.
/// Private -- nothing outside this module needs the record's subject, only the fields it carries.
fn imported_ontology_iri(label: &str) -> String {
    format!(
        "{}imported-ontology/{}",
        namespaces::DATA_NS,
        urlencoding::encode(label)
    )
}

/// IRI of the **named graph** an imported ontology's triples live in.
///
/// Public, unlike `imported_ontology_iri`: this is the graph a consumer has to name to query an
/// imported vocabulary (a SPARQL alignment query, or the config UI joining config instances
/// against declarations and imported concepts in one query -- #19 D5's argument for putting
/// declarations in a graph at all).
///
/// `urlencoding::encode` on the label is what makes the prefix test sound: an encoded label
/// contains no `/`, so `{IMPORTED_ONTOLOGY_GRAPH_PREFIX}{encoded}` can never reach outside the
/// prefix, and no label can be crafted to make this collide with [`crate::PRODUCT_GRAPH`]
/// (`.../data/graph/product`) or [`CONFIG_GRAPH`] (`.../data/graph/config`).
pub fn imported_ontology_graph_iri(label: &str) -> String {
    format!(
        "{IMPORTED_ONTOLOGY_GRAPH_PREFIX}{}",
        urlencoding::encode(label)
    )
}

fn remove_subject_from_named_graph(
    store: &ConfigStore,
    subject: &NamedNode,
    graph: &NamedNode,
) -> Result<()> {
    let quads: Vec<_> = store
        .inner()
        .quads_for_pattern(Some(subject.into()), None, None, Some(graph.into()))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for quad in quads {
        store.inner().remove(&quad)?;
    }
    store.persist_graph(graph)?;
    Ok(())
}

/// `remove_subject_from_named_graph` with a set of predicates **held back**.
///
/// The counterpart of [`remove_subject_predicate_from_named_graph`], and the shape a
/// `ConnectorNamespace::Core` kind needs (#13). That kind has no declared field set, so
/// there is no list to narrow the delete window *to* — which is why the whole-subject wipe
/// survived W6 and why the four undeclared kinds went on losing their
/// `{CORE_NS}targetKnowledgeBase` on every re-save.
///
/// Inverting the question answers it: `write_connector` does not need to know every
/// predicate it writes, only every predicate it does **not own**. That list is short, it is
/// the same for every kind, and it does not grow when a connector does.
///
/// Stated as a rule rather than a special case: **the idempotence wipe may not destroy a
/// triple this engine did not write.** `targetKnowledgeBase` is written by
/// `set_connector_target_kb` and by nothing here.
fn remove_subject_from_named_graph_except(
    store: &ConfigStore,
    subject: &NamedNode,
    graph: &NamedNode,
    keep: &[&NamedNode],
    persist: bool,
) -> Result<()> {
    let quads: Vec<_> = store
        .inner()
        .quads_for_pattern(Some(subject.into()), None, None, Some(graph.into()))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for quad in quads {
        if keep.iter().any(|p| quad.predicate.as_str() == p.as_str()) {
            continue;
        }
        store.inner().remove(&quad)?;
    }
    if persist {
        store.persist_graph(graph)?;
    }
    Ok(())
}

/// `remove_subject_from_named_graph` narrowed by one predicate -- the same
/// `quads_for_pattern` + `remove` loop with the predicate slot bound instead of wildcarded.
///
/// This exists for exactly one caller, `write_connector`'s idempotence wipe (phase F W6,
/// contreforts/contreforts-config#11 change **A**): the connector subject carries triples this
/// engine does **not** own -- `{CORE_NS}targetKnowledgeBase`, written by
/// `set_connector_target_kb` -- and a whole-subject delete destroys them on every save. See the
/// long comment at that call site for why the two windows must match.
fn remove_subject_predicate_from_named_graph(
    store: &ConfigStore,
    subject: &NamedNode,
    predicate: &NamedNode,
    graph: &NamedNode,
    persist: bool,
) -> Result<()> {
    let quads: Vec<_> = store
        .inner()
        .quads_for_pattern(
            Some(subject.into()),
            Some(predicate.into()),
            None,
            Some(graph.into()),
        )
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for quad in quads {
        store.inner().remove(&quad)?;
    }
    if persist {
        store.persist_graph(graph)?;
    }
    Ok(())
}

/// The two declared datatypes for which the empty string is a legitimate lexical form, spelled
/// out rather than derived from `namespaces::XSD` because that is a `static`, not a `const`, so
/// it cannot be concatenated at compile time. Read by `set_declared_connector`'s `Some("")` rule
/// -- see that method's doc comment for why an empty literal on any *other* declared datatype has
/// to be a refusal rather than a stored value.
const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
const XSD_ANY_URI: &str = "http://www.w3.org/2001/XMLSchema#anyURI";

/// The one normalisation of a caller-supplied connector label, shared by `remove_connector`'s
/// existing rule and the two generic declared-vocabulary methods: a `singleton` kind forces
/// `None`, a label-scoped kind defaults to `"default"`.
///
/// `namespaces::connector_iri` switches between the two-segment and the three-segment IRI shape
/// purely on `label.is_some()`, with **no** reference to `descriptor.singleton`, and its own doc
/// comment says that asymmetry "must not be collapsed into a single shape -- doing so would
/// silently change stored data". So an unnormalised `Option` reaching `connector_iri` addresses
/// a *different subject*: `("forgejo", "acme", None)` writes at the singleton IRI no
/// `get_forgejo_connector` ever reads and no `remove_connector` ever deletes, and
/// `("pennylane", "acme", Some("x"))` does the mirror image. `write_connector` itself deliberately
/// does not normalise -- every typed `set_*_connector` already hands it the right shape -- so
/// this is the generic route's own step, and both `get_declared_connector` and
/// `set_declared_connector` must apply it identically or reads and writes address different
/// subjects.
/// `set_declared_connector`'s secret-destination refusal (contreforts/contreforts-config#28).
///
/// A destination differs when the patch names it and its value, trimmed, is not the stored one,
/// trimmed; `None`, absent and empty all read as "no destination". A secret is missing when it is
/// stored non-empty and the patch neither sets nor clears it. Only the destinations of missing
/// secrets are reported as `changed`.
fn refuse_secret_destination_change(
    stored: &BTreeMap<String, String>,
    patch: &BTreeMap<String, Option<String>>,
    bindings: &[SecretBinding],
) -> Result<()> {
    let destination = |value: Option<&str>| value.map(str::trim).unwrap_or("").to_string();
    let differs = |field: &String| {
        patch.get(field).is_some_and(|new| {
            destination(new.as_deref()) != destination(stored.get(field).map(String::as_str))
        })
    };
    let mut changed = BTreeSet::new();
    let mut missing = BTreeSet::new();
    for binding in bindings {
        let held = stored
            .get(&binding.secret)
            .is_some_and(|value| !value.is_empty());
        if !held || patch.contains_key(&binding.secret) {
            continue;
        }
        let moved: Vec<&String> = binding.sends_to.iter().filter(|f| differs(f)).collect();
        if !moved.is_empty() {
            changed.extend(moved.into_iter().cloned());
            missing.insert(binding.secret.clone());
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(ConfigGraphError::SecretDestinationChanged {
        changed: changed.into_iter().collect(),
        missing: missing.into_iter().collect(),
    })
}

fn normalised_connector_label(
    descriptor: &ConnectorDescriptor,
    label: Option<&str>,
) -> Option<String> {
    if descriptor.singleton {
        None
    } else {
        Some(label.unwrap_or("default").to_string())
    }
}

// ── ConfigGraph ───────────────────────────────────────────────────────────────

/// CRUD interface for the configuration named graph.
pub struct ConfigGraph<'a> {
    store: &'a ConfigStore,
    graph: NamedNode,
    /// contreforts-kg#23: which connector kinds' namespaces are in force -- the *only* input
    /// `connector_namespace` reads. Required by every constructor, so it is a compile error to
    /// build a `ConfigGraph` without stating this; pass `ConnectorDeclarations::none()` to
    /// state "none in force" explicitly. Independent of `validator` below: two `ConfigGraph`s
    /// built with the same `declarations` resolve every connector's namespace identically
    /// whether or not either one also validates writes.
    declarations: ConnectorDeclarations<'a>,
    /// contreforts-kg#19: when present, every connector write additionally passes through it
    /// -- pure write-validation *policy*, no longer entangled with namespace resolution
    /// (contreforts-kg#23; see `declarations` above and this module's top-level doc comment).
    /// `None` for every call site across the workspace today (`new` below) -- wiring a real
    /// validator in is the composition root's job (e.g. `contreforts-config-api`,
    /// `dslabs/erp-sync`, each in their own repo), out of scope for this issue; see
    /// `with_validator`.
    validator: Option<&'a ConnectorValidator>,
}

impl<'a> ConfigGraph<'a> {
    /// `declarations` states, explicitly, which connector kinds have a declared namespace --
    /// there is no overload that omits it (contreforts-kg#23). No SHACL write-validation
    /// happens; see `with_validator` to add it without changing namespace resolution.
    pub fn new(store: &'a ConfigStore, declarations: ConnectorDeclarations<'a>) -> Self {
        Self {
            store,
            graph: NamedNode::new(CONFIG_GRAPH).expect("CONFIG_GRAPH is a valid IRI"),
            declarations,
            validator: None,
        }
    }

    /// Same as `new`, but every connector write additionally passes through `validator` first
    /// -- contreforts-kg#19. `validator` is built once (typically at process startup) from
    /// data handed to it by the caller (e.g. `contreforts-product::PRODUCT_GRAPH_TTL`);
    /// this crate itself never obtains that data on its own (see
    /// `contreforts_declaration::connector_validation`'s module docs for why).
    ///
    /// `declarations` and `validator` are independent parameters (contreforts-kg#23): passing
    /// `validator.declarations()` keeps namespace resolution and SHACL validation in sync with
    /// the same product graph, which is the common case, but nothing requires it -- a caller
    /// could pass a different `ConnectorDeclarations` (or `::none()`) and validation would
    /// still run against `validator`'s own shapes.
    pub fn with_validator(
        store: &'a ConfigStore,
        declarations: ConnectorDeclarations<'a>,
        validator: &'a ConnectorValidator,
    ) -> Self {
        Self {
            store,
            graph: NamedNode::new(CONFIG_GRAPH).expect("CONFIG_GRAPH is a valid IRI"),
            declarations,
            validator: Some(validator),
        }
    }

    // ── write helpers ─────────────────────────────────────────────────────────

    fn node(&self, iri: &str) -> Result<NamedNode> {
        NamedNode::new(iri).map_err(|_| ConfigGraphError::InvalidIri(iri.to_string()))
    }

    fn write_triple(&self, subject: &NamedNode, predicate_iri: &str, object: Term) -> Result<()> {
        let pred = self.node(predicate_iri)?;
        insert_in_named_graph(self.store, subject, &pred, &object, &self.graph, true)
    }

    /// `write_triple` without the per-call [`crate::ConfigStore::persist_graph`] -- for a caller
    /// that is about to make several such writes to `self.graph` (always the same physical file,
    /// see [`ConfigGraph`]'s `graph` field) and persist once itself after the last one, instead of
    /// re-serializing and re-persisting the whole graph after every single triple.
    fn write_triple_no_persist(
        &self,
        subject: &NamedNode,
        predicate_iri: &str,
        object: Term,
    ) -> Result<()> {
        let pred = self.node(predicate_iri)?;
        insert_in_named_graph(self.store, subject, &pred, &object, &self.graph, false)
    }

    /// Writes one field's literal, typed from `datatype_iri` when the declaration supplies one
    /// (contreforts-kg#25) -- a plain (untyped) literal otherwise, exactly as before this
    /// issue. `datatype_iri` is `None` for every case-2 (undeclared kind) write and for a
    /// declared field whose property shape has no `sh:datatype`; see
    /// `ConnectorNamespace::field_datatype`, the single place that decides which.
    fn write_literal(
        &self,
        subject: &NamedNode,
        predicate_iri: &str,
        value: &str,
        datatype_iri: Option<&str>,
    ) -> Result<()> {
        let literal = self.typed_literal(value, datatype_iri)?;
        self.write_triple(subject, predicate_iri, Term::Literal(literal))
    }

    /// `write_literal` without the per-call persist -- see [`Self::write_triple_no_persist`].
    fn write_literal_no_persist(
        &self,
        subject: &NamedNode,
        predicate_iri: &str,
        value: &str,
        datatype_iri: Option<&str>,
    ) -> Result<()> {
        let literal = self.typed_literal(value, datatype_iri)?;
        self.write_triple_no_persist(subject, predicate_iri, Term::Literal(literal))
    }

    /// Builds one field's literal term: `Literal::new_typed_literal(value, datatype)` when
    /// `datatype_iri` is `Some`, `Literal::new_simple_literal(value)` otherwise. Shared by
    /// `write_literal` (the actual store write) and `connector_instance_graph` (what SHACL
    /// validates) so the two can never encode a value differently -- contreforts-kg#25's
    /// "validation sees literal-for-literal what gets written" requirement, the same guarantee
    /// `write_connector`'s shared `resolved_fields` already gives the predicate IRIs and field
    /// set (contreforts-kg#19).
    fn typed_literal(&self, value: &str, datatype_iri: Option<&str>) -> Result<Literal> {
        Ok(match datatype_iri {
            Some(dt) => Literal::new_typed_literal(value, self.node(dt)?),
            None => Literal::new_simple_literal(value),
        })
    }

    fn write_type(&self, subject: &NamedNode, type_iri: &str) -> Result<()> {
        let type_node = self.node(type_iri)?;
        self.write_triple(subject, &format!("{RDF}type"), Term::NamedNode(type_node))
    }

    /// `write_type` without the per-call persist -- see [`Self::write_triple_no_persist`].
    fn write_type_no_persist(&self, subject: &NamedNode, type_iri: &str) -> Result<()> {
        let type_node = self.node(type_iri)?;
        self.write_triple_no_persist(subject, &format!("{RDF}type"), Term::NamedNode(type_node))
    }

    /// Resolve `descriptor.kind`'s `ConnectorNamespace` -- case 1 (declared) when
    /// `self.declarations` covers this kind, case 2 (`CORE_NS`) otherwise. The single call
    /// both `write_connector` and every read helper (`fetch_connector`,
    /// `list_connector_labels`) go through, so they can never resolve a connector's IRIs
    /// differently -- contreforts-kg#21. Reads `self.declarations` only, never
    /// `self.validator` -- contreforts-kg#23: whether writes are SHACL-checked must not change
    /// where a connector's triples live.
    fn connector_namespace(&self, descriptor: &ConnectorDescriptor) -> ConnectorNamespace<'a> {
        match self.declarations.connector_iris(descriptor.kind) {
            Some(iris) => ConnectorNamespace::Declared(iris),
            None => ConnectorNamespace::Core,
        }
    }

    // ── Generic connector engine ─────────────────────────────────────────────
    //
    // `set`/`get`/`list` for every connector kind go through exactly one of these three.

    /// Write (or idempotently replace) one connector's triples: the body shape every
    /// `set_*_connector` method shares. `label` selects `connector_iri`'s singleton vs.
    /// label-scoped IRI shape; `fields` is `(predicate, value)` — `None` values are skipped
    /// entirely, so an absent optional field stays absent rather than becoming an
    /// empty-string literal.
    fn write_connector(
        &self,
        company_slug: &str,
        descriptor: &ConnectorDescriptor,
        label: Option<&str>,
        fields: &[(&str, Option<&str>)],
    ) -> Result<()> {
        self.require_company(company_slug)?;

        let conn_iri = namespaces::connector_iri(descriptor.kind, company_slug, label);
        let conn_node = self.node(&conn_iri)?;
        let company_node = self.node(&namespaces::company_iri(company_slug))?;
        let ns = self.connector_namespace(descriptor);
        let type_iri = ns.class_iri(descriptor);

        // Resolved once -- `(predicate IRI, value, declared sh:datatype IRI)` for every field
        // actually present, `None`s already dropped -- and read by both the validation step
        // below and the store-write loop further down. contreforts-kg#19: "if the validated
        // instance is not identical to the written one, the check is theatre" -- sharing this
        // one list, rather than two separately-written field loops, is what rules that out
        // structurally rather than by convention. See `connector_write_validates_exactly_what_it_writes`
        // for the regression test. contreforts-kg#21: `ns.field_iri` is where each field's
        // predicate IRI is resolved -- declared (from the connector's own declaration) or
        // `CORE_NS`, uniformly for the whole connector; see `ConnectorNamespace::field_iri` for
        // why an incomplete declaration errors here rather than falling back per field.
        // contreforts-kg#25: `ns.field_datatype` resolves the same field's declared
        // `sh:datatype`, `None` when there is none to use -- see `ConnectorNamespace::field_datatype`.
        let mut resolved_fields: Vec<(String, &str, Option<&str>)> = Vec::new();
        for (predicate, value) in fields {
            if let Some(v) = value {
                let field_iri = ns.field_iri(predicate)?;
                let datatype_iri = ns.field_datatype(predicate);
                resolved_fields.push((field_iri, v, datatype_iri));
            }
        }

        // D5's second invariant (contreforts-workspace#58, comment 7969; #18 Q3): no config
        // record but a KB's own `KnowledgeBaseConfig.graph` may ever store its graph IRI
        // verbatim. Scoped to every field this generic engine writes -- all eleven connector
        // kinds funnel through here, so this is "one list, one caller" for the write path (the
        // same enumeration `validate_startup` re-checks at startup by scanning every
        // connector-typed subject) -- deliberately not a blanket scan of every stored literal in
        // the store, which would false-positive on `SparqlTemplateConfig.pattern` (free-text
        // SPARQL that may legitimately contain a graph IRI as query text, and which this engine
        // never writes: `set_sparql_template` has its own, separate write path).
        self.reject_kb_graph_reference(fields.iter().filter_map(|(_, v)| *v))?;

        if let Some(validator) = self.validator {
            // D8's create-versus-update asymmetry (contreforts-workspace#19, amended 2026-08-11).
            //
            // A required secret is required when a connector is **created** and
            // absent-means-unchanged when it is **updated** — the API never serves a secret back,
            // so a form submitting nothing for it is submitting "unchanged", not "clear". One
            // SHACL shape cannot say both, so the declaration carries two and the caller must
            // name which it means. `WriteIntent` has no default, deliberately: a caller that
            // forgot would silently get the permissive one, which is the failure this whole
            // mechanism exists to prevent.
            //
            // This engine decides it from the store rather than taking it as a parameter,
            // because `write_connector` is the body of all eleven `set_*_connector` methods and
            // of the generic route, and every one of them is a blind upsert — none of their
            // callers knows, or should have to know, whether the connector already exists.
            // Reading it here means the two cannot disagree.
            //
            // The probe is `rdf:type` specifically, not "any triple on the subject". The
            // connector subject can carry `{CORE_NS}targetKnowledgeBase` written by
            // `set_connector_target_kb` before any `set_*_connector` call — see the delete-window
            // comment below for why that predicate lives outside this engine's write window. A
            // whole-subject probe would read a connector that exists only as a KB link as
            // already created, and validate its first real write under the permissive shape.
            let rdf_type_node = self.node(&format!("{RDF}type"))?;
            let already_exists = self
                .store
                .inner()
                .quads_for_pattern(
                    Some((&conn_node).into()),
                    Some((&rdf_type_node).into()),
                    None,
                    Some((&self.graph).into()),
                )
                .next()
                .transpose()?
                .is_some();
            let intent = if already_exists {
                WriteIntent::Update
            } else {
                WriteIntent::Create
            };

            let instance = self.connector_instance_graph(&conn_iri, &type_iri, &resolved_fields)?;
            if let Err(violations) = validator.validate(intent, &type_iri, &instance) {
                let lines: Vec<String> = violations
                    .iter()
                    .enumerate()
                    .map(|(i, v)| format!("  {}. {v}", i + 1))
                    .collect();
                return Err(ConfigGraphError::ConnectorValidation(format!(
                    "connector '{}' ({} field(s)) violates its declared shape, {} violation(s):\n{}",
                    descriptor.kind,
                    resolved_fields.len(),
                    violations.len(),
                    lines.join("\n"),
                )));
            }
        }

        // Idempotent: clear this connector's existing triples first. That is the guarantee that
        // calling `set_*` again replaces rather than accumulates triples for this connector.
        //
        // **The delete window must equal the write window** (phase F W6,
        // contreforts/contreforts-config#11 change **A**). This used to be an unconditional
        // `remove_subject_from_named_graph`, i.e. `quads_for_pattern(Some(subject), None, None,
        // Some(graph))` -- *every* quad on the connector subject, with no predicate filter. But
        // the write window below is only `rdf:type` plus this kind's declared field set, and the
        // connector subject carries at least one triple this engine never writes:
        // `set_connector_target_kb` puts `{CORE_NS}targetKnowledgeBase` on it, and
        // `targetKnowledgeBase` appears in no connector's `declaration.ttl` (so it is in no
        // kind's `ConnectorIris::field_iris`, so no read-merge keyed on declared fields can carry
        // it forward either). The result was that a routine re-save -- through the generic route
        // *or* through any of the eleven typed `set_*_connector` methods -- silently destroyed
        // the connector's target-KB link, and D5's KB-delete guard keys on exactly that link, so
        // the knowledge base silently became deletable. Pinned by
        // `tests/declared_connector.rs::{set_declared_connector,set_forgejo_connector}_preserves_the_target_kb_link`
        // and, against the real declarations, by
        // `contreforts-config-api`'s `product/tests/declared_connector_seven_kinds.rs`.
        //
        // Narrowed for `ConnectorNamespace::Declared` only, deliberately: a `Core` kind (case 2,
        // no declaration) has no declared field set to narrow *to*, so there is no principled
        // predicate list and today's whole-subject wipe stays. That scope limit is itself pinned
        // -- `an_undeclared_kind_still_wipes_the_whole_subject` fails if a later change extends
        // the narrowing to `Core` kinds, making the extension a reviewed event rather than an
        // inherited one.
        match &ns {
            ConnectorNamespace::Declared(iris) => {
                let rdf_type = format!("{RDF}type");
                let predicates = iris.field_iris.values().map(String::as_str).chain([
                    // `rdf:type` is written unconditionally by `write_type` below, so it is part
                    // of the write window and must be part of the delete window.
                    rdf_type.as_str(),
                ]);
                for predicate_iri in predicates {
                    let pred = self.node(predicate_iri)?;
                    remove_subject_predicate_from_named_graph(
                        self.store,
                        &conn_node,
                        &pred,
                        &self.graph,
                        false,
                    )?;
                }
            }
            ConnectorNamespace::Core => {
                // Still a whole-subject wipe -- an undeclared kind has no field set to
                // narrow *to*, which is why W6 left it alone -- but no longer a wipe of
                // triples this engine does not own (#13).
                //
                // The four kinds in `UNDECLARED_CONNECTOR_KINDS` (`matrix`, `smtp`,
                // `vector_store`, `visio`) were losing `targetKnowledgeBase` on every
                // re-save through their typed `set_*_connector`, and D5's KB-delete guard
                // keys on exactly that link -- so the knowledge base silently became
                // deletable, and a save nobody thought of as a write to the KB graph was
                // what unlocked it.
                let target_kb = self.node(&format!("{CORE_NS}targetKnowledgeBase"))?;
                remove_subject_from_named_graph_except(
                    self.store,
                    &conn_node,
                    &self.graph,
                    &[&target_kb],
                    false,
                )?;
            }
        }

        // Every delete and write above targets `self.graph` in-memory only (`persist: false` /
        // `_no_persist`) -- a single `persist_graph` call below, once every mutation this call
        // makes is applied, replaces what used to be one full graph dump + atomic write + backup
        // rotation per deleted predicate and per written field.
        self.write_type_no_persist(&conn_node, &type_iri)?;
        for (predicate_iri, value, datatype_iri) in &resolved_fields {
            self.write_literal_no_persist(&conn_node, predicate_iri, value, *datatype_iri)?;
        }
        self.write_triple_no_persist(
            &company_node,
            &format!("{CORE_NS}hasConnector"),
            Term::NamedNode(conn_node),
        )?;

        self.store.persist_graph(&self.graph)?;
        Ok(())
    }

    /// Builds the small RDF graph a `write_connector` call is about to write for one
    /// connector: `<conn_iri> a <type_iri>` plus `<conn_iri> <predicate_iri> "value"^^<datatype>`
    /// (or a plain literal when no datatype is declared) for every entry in `resolved_fields` --
    /// exactly the two write loops right below it in `write_connector` produce, from the same
    /// inputs, via the same `typed_literal` helper (contreforts-kg#25). This exists only so
    /// `ConnectorValidator::validate` (contreforts-kg#19) checks the instance that is about to
    /// be stored, not a hand-maintained approximation of it that could silently drift from
    /// what `write_type`/`write_literal` actually do -- see
    /// `connector_instance_graph_matches_typed_write` for the regression test that fails if
    /// the two ever diverge on datatypes specifically.
    fn connector_instance_graph(
        &self,
        conn_iri: &str,
        type_iri: &str,
        resolved_fields: &[(String, &str, Option<&str>)],
    ) -> Result<Graph> {
        let subject = self.node(conn_iri)?;
        let type_node = self.node(type_iri)?;
        let rdf_type = self.node(&format!("{RDF}type"))?;

        let mut instance = Graph::new();
        instance.insert(TripleRef::new(&subject, &rdf_type, &type_node));
        for (predicate_iri, value, datatype_iri) in resolved_fields {
            let predicate = self.node(predicate_iri)?;
            let literal = self.typed_literal(value, *datatype_iri)?;
            instance.insert(TripleRef::new(&subject, &predicate, &literal));
        }
        Ok(instance)
    }

    /// Fetch every requested field for one connector, or `None` if the node does not exist
    /// with the descriptor's type and all `required` fields present. `fields` is
    /// `(predicate, required)`; required predicates sit in the main graph pattern (missing
    /// one means no match at all, mirroring every hand-written `get_*` query this replaces),
    /// optional ones are each wrapped in their own `OPTIONAL { }`.
    fn fetch_connector(
        &self,
        company_slug: &str,
        descriptor: &ConnectorDescriptor,
        label: Option<&str>,
        fields: &[(&str, bool)],
    ) -> Result<Option<BTreeMap<String, String>>> {
        let conn_iri = namespaces::connector_iri(descriptor.kind, company_slug, label);
        let ns = self.connector_namespace(descriptor);
        let type_iri = ns.class_iri(descriptor);

        let mut select_vars = String::new();
        let mut required_clause = String::new();
        let mut optional_clause = String::new();
        for (predicate, required) in fields {
            let pred_iri = ns.field_iri(predicate)?;
            select_vars.push_str(&format!("?{predicate} "));
            if *required {
                required_clause.push_str(&format!(" ; <{pred_iri}> ?{predicate}"));
            } else {
                optional_clause.push_str(&format!(
                    " OPTIONAL {{ <{conn_iri}> <{pred_iri}> ?{predicate} }}"
                ));
            }
        }

        let sparql = format!(
            "SELECT {select_vars}WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               <{conn_iri}> a <{type_iri}>{required_clause} .{optional_clause} \
             }} }}"
        );

        let rows = self.store.select(&sparql)?;
        match rows.first() {
            None => Ok(None),
            Some(row) => {
                let mut values = BTreeMap::new();
                for (predicate, _) in fields {
                    if let Some(v) = col(row, predicate) {
                        values.insert((*predicate).to_string(), v);
                    }
                }
                Ok(Some(values))
            }
        }
    }

    /// Labels of every connector of one type registered for a company, via the same
    /// `<company> hasConnector ?conn . ?conn a <Type> ; label ?label` pattern every
    /// label-scoped `list_*` used to spell out individually.
    fn list_connector_labels(
        &self,
        company_slug: &str,
        descriptor: &ConnectorDescriptor,
    ) -> Result<Vec<String>> {
        let company_iri = namespaces::company_iri(company_slug);
        let ns = self.connector_namespace(descriptor);
        let type_iri = ns.class_iri(descriptor);
        let label_iri = ns.field_iri("label")?;
        // `hasConnector` links a company to its connector: company-level, stays `CORE_NS`
        // regardless of the connector's own namespace -- contreforts-kg#21 does not migrate it.
        let sparql = format!(
            "SELECT ?label WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               <{company_iri}> <{CORE_NS}hasConnector> ?conn . \
               ?conn a <{type_iri}> ; <{label_iri}> ?label \
             }} }}"
        );
        Ok(self
            .store
            .select(&sparql)?
            .into_iter()
            .filter_map(|row| col(&row, "label"))
            .collect())
    }

    /// Labels of every configured instance of a declared, label-scoped `kind` for a company,
    /// unsorted. For a singleton kind, `["default"]` when it is configured and `[]` otherwise
    /// (singletons carry no label). Errors like [`Self::get_declared_connector`] for an unknown
    /// or undeclared kind.
    pub fn list_declared_connector_labels(
        &self,
        company_slug: &str,
        kind: &str,
    ) -> Result<Vec<String>> {
        let (descriptor, _) = self.resolve_declared_connector(kind)?;
        if descriptor.singleton {
            let configured = self
                .get_declared_connector(company_slug, kind, None)?
                .is_some();
            return Ok(if configured {
                vec!["default".to_string()]
            } else {
                Vec::new()
            });
        }
        self.list_connector_labels(company_slug, descriptor)
    }

    // ── Generic declared-vocabulary connector read/write ─────────────────────
    //
    // Phase F W6 (contreforts/contreforts-config#11). `get_declared_connector` /
    // `set_declared_connector` are the two methods W7's
    // `GET|PUT /api/v1/companies/{slug}/connector-values/{kind}[/{label}]` is the HTTP face of,
    // and the reason the generated config UI needs no per-kind Rust: both are keyed by
    // **declared local name** (`instanceUrl`, `apiSecret`, `authMode`, …), the vocabulary
    // `write_connector`/`fetch_connector` already speak, with no per-kind match arm anywhere
    // below.
    //
    // **What this does not solve, stated here rather than discovered later.**
    //
    // 1. *The write is not atomic.* `set_declared_connector` is read → merge → delete → rewrite,
    //    and `ConfigStore` exposes no transaction API. Two concurrent calls can interleave as
    //    read-A, read-B, write-A, write-B, and A's field is lost -- the same class of loss the
    //    read-merge exists to prevent, reintroduced by the mechanism itself. In practice
    //    `contreforts-config-api` funnels every write through a single writer actor
    //    (`src/server.rs`'s `spawn_writer`), which serialises them -- but that is the API's
    //    property, not this crate's, and a second embedder gets no such guarantee.
    //    contreforts-config#11 "Unsettled 4" leaves whether to add a transaction out of scope.
    // 2. *`reject_kb_graph_reference` now sees carried-forward values.* `write_connector` runs
    //    D5's guard over every `Some` value it is handed, and after the merge that set includes
    //    stored values the caller never touched. A connector that somehow acquired a KB graph
    //    IRI in a field (reachable only through the raw SPARQL `update` route, which bypasses
    //    write-time guards -- this crate records that itself) becomes unsavable through the
    //    generic route with an error naming a field the user never edited. Loud failure, not
    //    loss; contreforts-config#11 "Unsettled 5".
    // 3. *Requiredness is not surfaced on the read side.* `get_declared_connector` marks every
    //    field optional, so it cannot distinguish "stored, empty" from "never stored" beyond the
    //    key being absent from the map. contreforts-config#11 "Unsettled 2"; W7's `GET` contract
    //    may want more.

    /// Resolve `kind` to its `(descriptor, declared IRIs)` pair, or a **named** error.
    ///
    /// Two distinct refusals, neither of them a silent fallback:
    ///
    /// - `kind` is in no `ConnectorDescriptor` at all -- an unrecognised string, not a connector.
    ///   `InvalidIri`, matching `remove_connector`'s existing refusal for the same input.
    /// - `kind` is a real connector kind but `self.declarations` has no entry for it, i.e. it
    ///   resolves to `ConnectorNamespace::Core`. **Not** a `CORE_NS` fallback: a generic route
    ///   over an undeclared kind has no vocabulary to key on, so it would accept *any* field name
    ///   and store it under `core:` -- exactly the mixed-namespace state
    ///   `ConnectorNamespace::field_iri` already refuses per field (contreforts-kg#21). The four
    ///   undeclared kinds today are `matrix`, `smtp`, `vector_store` and `visio`, each of which
    ///   has its own typed screen; this is the error a route renders for them.
    fn resolve_declared_connector(
        &self,
        kind: &str,
    ) -> Result<(&'static ConnectorDescriptor, &'a ConnectorIris)> {
        let descriptor = connector_descriptors()
            .into_iter()
            .find(|d| d.kind == kind)
            .ok_or_else(|| {
                ConfigGraphError::InvalidIri(format!(
                    "unknown connector kind '{kind}' (expected \
                     erpnext|pennylane|forgejo|gitlab|o365|caldav|matrix|smtp|vector_store|stalwart|visio)"
                ))
            })?;
        let iris = self.declarations.connector_iris(kind).ok_or_else(|| {
            ConfigGraphError::ConnectorValidation(format!(
                "connector kind '{kind}' has no declaration in force -- a generic \
                 declared-vocabulary read/write has no field vocabulary to key on for it, and \
                 core: is not a fallback (contreforts-kg#21)"
            ))
        })?;
        Ok((descriptor, iris))
    }

    /// This kind's declared field names, sorted -- the read window, the write window and the
    /// accepted patch-key set, all from the one source (`ConnectorIris::field_iris`) so they
    /// cannot drift apart.
    ///
    /// Sorted only for determinism of the generated SPARQL and of error messages; nothing
    /// depends on the order.
    fn declared_field_names(iris: &'a ConnectorIris) -> Vec<&'a str> {
        let mut names: Vec<&str> = iris.field_iris.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }

    /// Read one connector's stored values, keyed by declared local name.
    ///
    /// `Ok(None)` when the connector is not configured; `Ok(Some(map))` otherwise, where the map
    /// holds an entry for exactly the fields that have a stored triple -- an absent key means "no
    /// triple", never an empty-string placeholder (which would be indistinguishable from a stored
    /// empty literal).
    ///
    /// **Every field is queried as optional**, deliberately. `fetch_connector` puts *required*
    /// predicates in the main graph pattern, so a partially-populated connector would match
    /// nothing at all and read back as `Ok(None)` -- a user who cleared one field could then
    /// neither see nor repair any of the others through the same form. Existence is still
    /// enforced: the `<conn> a <type>` pattern remains, so an unconfigured connector is still
    /// `Ok(None)` rather than `Ok(Some({}))`.
    ///
    /// That makes this reader deliberately more lenient than the typed `get_*_connector` getters,
    /// which mark most fields required. The asymmetry is pinned by
    /// `clearing_a_typed_getters_required_field_hides_the_connector_from_it_but_not_from_the_generic_reader`.
    ///
    /// `label` is normalised exactly as `remove_connector` normalises it; see
    /// `normalised_connector_label`. `require_company` runs first -- `fetch_connector` alone does
    /// not check it, so an unregistered company would otherwise be `Ok(None)`, indistinguishable
    /// from "company exists, connector not configured", and W7 serves both from one route.
    pub fn get_declared_connector(
        &self,
        company_slug: &str,
        kind: &str,
        label: Option<&str>,
    ) -> Result<Option<BTreeMap<String, String>>> {
        self.require_company(company_slug)?;
        let (descriptor, iris) = self.resolve_declared_connector(kind)?;
        let normalised = normalised_connector_label(descriptor, label);

        let fields: Vec<(&str, bool)> = Self::declared_field_names(iris)
            .into_iter()
            .map(|name| (name, false))
            .collect();
        self.fetch_connector(company_slug, descriptor, normalised.as_deref(), &fields)
    }

    /// Apply a patch to one connector, keyed by declared local name.
    ///
    /// # The four request states -- omitting a field and clearing a field are different actions
    ///
    /// `patch` is `BTreeMap<String, Option<String>>` and **not** `BTreeMap<String, String>`
    /// precisely because the latter cannot express the user's actions: it has no value meaning
    /// "clear this field".
    ///
    /// | request state | meaning | behaviour |
    /// |---|---|---|
    /// | key **absent** | the client is not talking about this field | **unchanged** -- the stored value is carried forward |
    /// | key present, `Some(v)`, `v != ""` | set it | write `v` |
    /// | key present, `None` | the user emptied the field and saved | **clear** -- no triple is written |
    /// | key present, `Some("")` | a browser posts `""`, not JSON `null` | an empty literal for a declared `xsd:string`/`xsd:anyURI` field (or an undeclared datatype); `Err(ConnectorValidation)` naming the field and its datatype for **any other** declared datatype, whether or not a validator is wired |
    ///
    /// The absent/`None` distinction is the whole point of the method. `write_connector` drops
    /// `None` values before it does anything else and then clears the connector, so a route that
    /// forwarded "field missing from the request body" straight through as `None` would **delete
    /// the stored value**. W7 serves `GET /connector-values` with secrets elided (D8), so
    /// "absent" is the *normal* state of every secret on a form round trip -- an elided secret
    /// coming back must never be indistinguishable from the user clearing that secret.
    ///
    /// SHACL does not save you here even with a validator wired: it runs before anything is
    /// removed, but only rejects a *missing* field some applicable shape requires. A field
    /// optional in every applicable shape -- `o365:refreshToken`, `o365:userPrincipal`,
    /// `o365:customer`, `caldav:calendarHome`, `caldav:customer`, `pennylane:baseUrl`,
    /// `stalwart:smtpRelayHost`, `stalwart:customer` -- validates cleanly and is destroyed. And
    /// `ConfigGraph::new` leaves `validator: None`, so the no-validator case is the default one.
    ///
    /// The `Some("")` rule is not decoration either. `typed_literal` builds
    /// `Literal::new_typed_literal(value, datatype)` with **no** lexical check, so
    /// `""^^xsd:integer` is constructible; with no validator wired it is stored, and every
    /// subsequent read of that connector then fails, because `parse_declared_field` returns
    /// `Err(DeclaredFieldMismatch)` for a declared kind rather than defaulting. The connector
    /// becomes unreadable with no path back through the same form. Four stalwart fields are
    /// `xsd:integer`. The refusal therefore happens **before** anything is written, and is
    /// independent of `self.validator`.
    ///
    /// # Variant reconciliation
    ///
    /// `variants` carries W4's `VariantRule`s for `kind` -- field ids only, no RDF. When the
    /// merged field set selects an alternative (its `discriminant_field` holds that rule's
    /// `discriminant_value`), every field that alternative `hidden`s is dropped from the merge
    /// before the write. Without this step "absent key = unchanged" and "switching caldav from
    /// `basic` to `bearer` leaves no `username`/`password`" contradict each other: the carried
    /// forward `username`/`password` hit the bearer alternative's `sh:maxCount 0` markers and the
    /// switch is simply impossible -- and with no validator wired it *succeeds*, leaving a live
    /// credential stored for an auth mode the connector no longer uses.
    ///
    /// The rules are a parameter rather than something this crate derives, per
    /// contreforts-config#11 "Unsettled 1" option (a): `ConnectorIris` carries nothing about
    /// `sh:xone`, `ConfigGraph` holds no `Declaration` and no TTL, and re-parsing here would give
    /// this crate a second parsing path. An empty slice means "no variants", which is correct and
    /// a no-op for the five of the seven declared kinds that declare no `sh:xone` (erpnext,
    /// pennylane, forgejo, gitlab, stalwart).
    ///
    /// # Secret destinations
    ///
    /// `secret_bindings` carries W4's [`SecretBinding`]s for `kind` (`contreforts:sendsTo`,
    /// contreforts/contreforts-config#28): each secret field and the fields that say where it is
    /// sent. A patch that changes a bound field of a stored connector, and neither re-sends nor
    /// clears (`None`) a stored, non-empty secret bound to it, is refused with
    /// [`ConfigGraphError::SecretDestinationChanged`]: by "absent key = unchanged" the stored
    /// secret would otherwise stay, and the next connection would send it to the new
    /// destination. Clearing a destination is a change too (a field with a default falls back to
    /// it). The comparison trims both sides, and treats `None` and an empty value alike, since
    /// nothing between the route and the store normalises a value. Checked against the read the
    /// merge starts from, inside this call, so it holds as far as the write itself does (see the
    /// section comment above on atomicity).
    ///
    /// A parameter for the same reason `variants` is: this crate holds no declaration. An empty
    /// slice means "no bindings" and checks nothing.
    ///
    /// # `label` is the IRI segment and a declared field at once
    ///
    /// On five of the seven kinds `label` is simultaneously an IRI segment and a declared
    /// `sh:path`. The typed setters keep the two equal by construction. A generic patch could
    /// break that -- `{label: Some("new")}` against IRI segment `old` writes subject `…/old`
    /// carrying `label "new"`, after which `list_connector_labels` (which reads the *field*)
    /// reports `new`, `get_<kind>_connector(company, "new")` returns `Ok(None)`, and
    /// `remove_connector(company, kind, Some("new"))` (which addresses by the *IRI segment*)
    /// deletes nothing: the stored secret is stranded at an unaddressable IRI. So a patch whose
    /// `label` differs from the normalised `label` argument is rejected, naming both. Renaming a
    /// connector is not supported through this path.
    ///
    /// Conversely the declared `label` field is **filled from the normalised label argument**,
    /// on create and on update alike, so a caller never has to state the same string twice and
    /// can never clear it: writing no `label` triple produces a connector `list_connector_labels`
    /// cannot see and `get_<kind>_connector` cannot read -- the exact failure the rename rejection
    /// exists to prevent.
    ///
    /// # Refusals
    ///
    /// Unknown `kind`, or a kind with no declaration in force: see
    /// `resolve_declared_connector`. A patch key that is not a declared field: `Err` naming the
    /// key -- **not** silently projected onto the declared set, because for a form-driven `PUT`
    /// of a secret the silent branch is a write the client reads back as success while the value
    /// was never stored. Unregistered company: `Err` from `require_company`.
    ///
    /// A changed destination whose stored secret is left out: `SecretDestinationChanged`, see
    /// above.
    ///
    /// Every refusal above happens before the merge and before any store mutation, so a rejected
    /// patch writes nothing at all and leaves the stored connector untouched.
    ///
    /// See the section comment above this method for what it deliberately does not solve
    /// (atomicity, D5's widened guard input, read-side requiredness).
    pub fn set_declared_connector(
        &self,
        company_slug: &str,
        kind: &str,
        label: Option<&str>,
        patch: &BTreeMap<String, Option<String>>,
        variants: &[VariantRule],
        secret_bindings: &[SecretBinding],
    ) -> Result<()> {
        self.require_company(company_slug)?;
        let (descriptor, iris) = self.resolve_declared_connector(kind)?;
        let normalised = normalised_connector_label(descriptor, label);

        // ── Refusals, all before any read and any write ──────────────────────

        for key in patch.keys() {
            if !iris.field_iris.contains_key(key) {
                return Err(ConfigGraphError::ConnectorValidation(format!(
                    "connector kind '{kind}' declares no field '{key}' -- a patch key that is \
                     not a declared field is rejected rather than discarded, because a silently \
                     dropped key is a value the client believes it saved"
                )));
            }
        }

        if let Some(Some(patched_label)) = patch.get("label")
            && Some(patched_label.as_str()) != normalised.as_deref()
        {
            return Err(ConfigGraphError::ConnectorValidation(format!(
                "connector is addressed by label '{}' but the patch sets label \
                 '{patched_label}' -- renaming a connector is not supported through this path: \
                 the IRI segment and the declared `label` field must stay equal or the stored \
                 connector becomes unreadable and undeletable",
                normalised.as_deref().unwrap_or("<none>")
            )));
        }

        for (key, value) in patch {
            if value.as_deref() == Some("")
                && let Some(datatype) = iris.field_datatypes.get(key)
                && datatype != XSD_STRING
                && datatype != XSD_ANY_URI
            {
                return Err(ConfigGraphError::ConnectorValidation(format!(
                    "field '{key}' declares sh:datatype <{datatype}> and the empty string is \
                     not a valid lexical form for it -- storing \"\"^^<{datatype}> would make \
                     every subsequent read of this connector fail with DeclaredFieldMismatch, \
                     with no path back through the same form"
                )));
            }
        }

        // ── Read, merge, reconcile ───────────────────────────────────────────

        let names = Self::declared_field_names(iris);
        let read_fields: Vec<(&str, bool)> = names.iter().map(|name| (*name, false)).collect();
        let stored = self.fetch_connector(
            company_slug,
            descriptor,
            normalised.as_deref(),
            &read_fields,
        )?;
        // Against the read the merge starts from, so the check and the write see one state.
        if let Some(stored) = &stored {
            refuse_secret_destination_change(stored, patch, secret_bindings)?;
        }
        // `unwrap_or_default` is the create case: nothing stored yet, so the merge starts empty
        // and the patch is the whole connector.
        let mut merged = stored.unwrap_or_default();

        for (key, value) in patch {
            match value {
                Some(v) => merged.insert(key.clone(), v.clone()),
                None => merged.remove(key),
            };
        }

        if iris.field_iris.contains_key("label")
            && let Some(normalised_label) = normalised.as_deref()
        {
            merged.insert("label".to_string(), normalised_label.to_string());
        }

        // The discriminant must name an alternative that exists (#14).
        //
        // Without this, an unrecognised value simply matched no `VariantRule`, nothing was
        // hidden, and the write succeeded. The typed getter then reported the **wrong auth
        // mode**, because its discriminant match is a two-arm `match` with a catch-all:
        //
        // ```
        // set caldav authMode=""  -> Ok(())
        // get_caldav_connector    -> Ok(Some(.. auth: Bearer { token: "" } ..))
        // ```
        //
        // …while the generic reader still returned the stored `username`/`password`. Not data
        // loss — a silent disagreement between the typed and the generic API about what the
        // connector *is*, with no error on either side. `""` and `"bogus"` behave identically,
        // which is why refusing only the empty string would have been arbitrary.
        //
        // **Scoped to the discriminant, and only when rules were supplied.** A caller passing
        // `&[]` gets no check — there is nothing to check against, and inventing one would mean
        // this method deciding which fields are discriminants, which is W4's job. `variants` is
        // exactly the information needed and the method already has it.
        //
        // The production path was never exposed: `contreforts-config-api` builds its graph
        // `with_validator`, and SHACL's `sh:xone` rejects both values before anything is stored.
        // This closes the default constructor, `ConfigGraph::new`, which leaves `validator:
        // None` and is what an embedder gets.
        let mut discriminant_fields: Vec<&str> = variants
            .iter()
            .map(|rule| rule.discriminant_field.as_str())
            .collect();
        discriminant_fields.sort_unstable();
        discriminant_fields.dedup();
        for field in discriminant_fields {
            let Some(stored) = merged.get(field) else {
                // Absent is not this check's business: whether the discriminant is required
                // is `sh:minCount`'s to say, and the validator's to enforce.
                continue;
            };
            let mut accepted: Vec<&str> = variants
                .iter()
                .filter(|rule| rule.discriminant_field == field)
                .map(|rule| rule.discriminant_value.as_str())
                .collect();
            if accepted.iter().any(|value| value == stored) {
                continue;
            }
            accepted.sort_unstable();
            return Err(ConfigGraphError::ConnectorValidation(format!(
                "connector kind '{kind}': field '{field}' selects which alternative of an \
                 sh:xone this connector is, and {stored:?} names none of them (declared: {}). \
                 Storing it would succeed and then be read back as the wrong alternative -- \
                 the typed getter falls through to its catch-all arm while the generic reader \
                 still sees the other alternative's fields, and neither reports an error",
                accepted
                    .iter()
                    .map(|v| format!("{v:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }

        if let Some(rule) = variants
            .iter()
            .find(|rule| merged.get(&rule.discriminant_field) == Some(&rule.discriminant_value))
        {
            for hidden in &rule.hidden {
                merged.remove(hidden);
            }
        }

        // ── Write ────────────────────────────────────────────────────────────
        //
        // Every declared field is passed, `None` for the ones the merge does not hold --
        // `write_connector` drops those, and change **A** has already made its delete window the
        // declared field set plus `rdf:type`, so a dropped field is genuinely removed while
        // triples this engine does not own (`core:targetKnowledgeBase`) survive.
        let pairs: Vec<(&str, Option<&str>)> = names
            .iter()
            .map(|name| (*name, merged.get(*name).map(String::as_str)))
            .collect();
        self.write_connector(company_slug, descriptor, normalised.as_deref(), &pairs)
    }

    // ── Company CRUD ──────────────────────────────────────────────────────────

    /// Register a new company in the config graph.
    /// Calling this again with the same slug is idempotent (overwrites name).
    pub fn add_company(&self, config: &CompanyConfig) -> Result<()> {
        let iri = namespaces::company_iri(&config.slug);
        let subject = self.node(&iri)?;

        // Remove stale name triples to make this idempotent.
        let name_pred = self.node(&format!("{CORE_NS}name"))?;
        let quads: Vec<_> = self
            .store
            .inner()
            .quads_for_pattern(
                Some((&subject).into()),
                Some((&name_pred).into()),
                None,
                Some((&self.graph).into()),
            )
            .collect::<std::result::Result<_, _>>()?;
        for q in quads {
            self.store.inner().remove(&q)?;
        }

        self.write_type(&subject, &format!("{CORE_NS}Company"))?;
        self.write_literal(&subject, &format!("{CORE_NS}slug"), &config.slug, None)?;
        self.write_literal(&subject, &format!("{CORE_NS}name"), &config.name, None)?;
        Ok(())
    }

    /// Return all registered companies.
    pub fn list_companies(&self) -> Result<Vec<CompanyConfig>> {
        let sparql = format!(
            "SELECT ?slug ?name WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               ?c a <{CORE_NS}Company> ; <{CORE_NS}slug> ?slug ; <{CORE_NS}name> ?name \
             }} }}"
        );
        self.store
            .select(&sparql)?
            .into_iter()
            .map(|row| {
                Ok(CompanyConfig {
                    slug: col(&row, "slug")
                        .ok_or_else(|| ConfigGraphError::InvalidIri("missing slug".into()))?,
                    name: col(&row, "name")
                        .ok_or_else(|| ConfigGraphError::InvalidIri("missing name".into()))?,
                })
            })
            .collect()
    }

    /// Fetch a single company by slug, or `None` if not found.
    pub fn get_company(&self, slug: &str) -> Result<Option<CompanyConfig>> {
        let company_iri = namespaces::company_iri(slug);
        let sparql = format!(
            "SELECT ?name WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               <{company_iri}> a <{CORE_NS}Company> ; <{CORE_NS}name> ?name \
             }} }}"
        );
        let rows = self.store.select(&sparql)?;
        match rows.first() {
            None => Ok(None),
            Some(row) => Ok(Some(CompanyConfig {
                slug: slug.to_string(),
                name: col(row, "name")
                    .ok_or_else(|| ConfigGraphError::InvalidIri("missing name".into()))?,
            })),
        }
    }

    /// Remove a company and all its connectors from the config graph.
    pub fn remove_company(&self, slug: &str) -> Result<()> {
        for connector in self.list_connectors(slug)? {
            self.remove_connector(slug, connector.connector_type(), connector.label())?;
        }
        let iri = namespaces::company_iri(slug);
        let subject = self.node(&iri)?;
        remove_subject_from_named_graph(self.store, &subject, &self.graph)
    }

    // ── Connector CRUD ────────────────────────────────────────────────────────
    //
    // Each `set_*`/`get_*`/`list_*` below is a thin, source-compatible wrapper: it builds the
    // field list this one kind needs (including the two auth enums, which pick a different
    // predicate set per variant) and hands it to the generic engine above. None of them touch
    // `require_company`, `remove_subject_from_named_graph`, `write_type` or the
    // `hasConnector` link directly any more — that shape now lives in exactly one place.

    /// Register or replace an ERPNext connector for a company (label-scoped).
    pub fn set_erpnext_connector(
        &self,
        company_slug: &str,
        config: &ErpNextConnectorConfig,
    ) -> Result<()> {
        self.write_connector(
            company_slug,
            &ERPNEXT,
            Some(&config.label),
            &[
                ("label", Some(config.label.as_str())),
                ("companyName", Some(config.company_name.as_str())),
                ("instanceUrl", Some(config.url.as_str())),
                ("apiKey", Some(config.api_key.as_str())),
                ("apiSecret", Some(config.api_secret.as_str())),
            ],
        )
    }

    /// Register or replace the Pennylane connector for a company.
    pub fn set_pennylane_connector(
        &self,
        company_slug: &str,
        config: &PennylaneConnectorConfig,
    ) -> Result<()> {
        self.write_connector(
            company_slug,
            &PENNYLANE,
            None,
            &[
                ("token", Some(config.token.as_str())),
                ("baseUrl", config.base_url.as_deref()),
            ],
        )
    }

    /// Register or replace a Forgejo connector for a company (label-scoped).
    pub fn set_forgejo_connector(
        &self,
        company_slug: &str,
        config: &ForgejoConnectorConfig,
    ) -> Result<()> {
        self.write_connector(
            company_slug,
            &FORGEJO,
            Some(&config.label),
            &[
                ("label", Some(config.label.as_str())),
                ("instanceUrl", Some(config.url.as_str())),
                ("token", Some(config.token.as_str())),
            ],
        )
    }

    /// Register or replace a GitLab connector for a company (label-scoped).
    pub fn set_gitlab_connector(
        &self,
        company_slug: &str,
        config: &GitlabConnectorConfig,
    ) -> Result<()> {
        self.write_connector(
            company_slug,
            &GITLAB,
            Some(&config.label),
            &[
                ("label", Some(config.label.as_str())),
                ("instanceUrl", Some(config.url.as_str())),
                ("token", Some(config.token.as_str())),
            ],
        )
    }

    /// Fetch a specific ERPNext connector by label, or `None` if not configured.
    pub fn get_erpnext_connector(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<ErpNextConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &ERPNEXT,
            Some(label),
            &[
                ("companyName", true),
                ("instanceUrl", true),
                ("apiKey", true),
                ("apiSecret", true),
            ],
        )?;
        Ok(fields.map(|f| ErpNextConnectorConfig {
            label: label.to_string(),
            company_name: f.get("companyName").cloned().unwrap_or_default(),
            url: f.get("instanceUrl").cloned().unwrap_or_default(),
            api_key: f.get("apiKey").cloned().unwrap_or_default(),
            api_secret: f.get("apiSecret").cloned().unwrap_or_default(),
        }))
    }

    /// List all ERPNext connectors for a company.
    pub fn list_erpnext_connectors(
        &self,
        company_slug: &str,
    ) -> Result<Vec<ErpNextConnectorConfig>> {
        self.list_connector_labels(company_slug, &ERPNEXT)?
            .into_iter()
            .filter_map(|label| self.get_erpnext_connector(company_slug, &label).transpose())
            .collect()
    }

    /// Fetch the Pennylane connector for a company, or `None` if not configured.
    pub fn get_pennylane_connector(
        &self,
        company_slug: &str,
    ) -> Result<Option<PennylaneConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &PENNYLANE,
            None,
            &[("token", true), ("baseUrl", false)],
        )?;
        Ok(fields.map(|f| PennylaneConnectorConfig {
            token: f.get("token").cloned().unwrap_or_default(),
            base_url: f.get("baseUrl").cloned(),
        }))
    }

    /// Fetch a specific Forgejo connector by label, or `None` if not configured.
    pub fn get_forgejo_connector(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<ForgejoConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &FORGEJO,
            Some(label),
            &[("instanceUrl", true), ("token", true)],
        )?;
        Ok(fields.map(|f| ForgejoConnectorConfig {
            label: label.to_string(),
            url: f.get("instanceUrl").cloned().unwrap_or_default(),
            token: f.get("token").cloned().unwrap_or_default(),
        }))
    }

    /// List all Forgejo connectors for a company.
    pub fn list_forgejo_connectors(
        &self,
        company_slug: &str,
    ) -> Result<Vec<ForgejoConnectorConfig>> {
        self.list_connector_labels(company_slug, &FORGEJO)?
            .into_iter()
            .filter_map(|label| self.get_forgejo_connector(company_slug, &label).transpose())
            .collect()
    }

    /// Fetch a specific GitLab connector by label, or `None` if not configured.
    pub fn get_gitlab_connector(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<GitlabConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &GITLAB,
            Some(label),
            &[("instanceUrl", true), ("token", true)],
        )?;
        Ok(fields.map(|f| GitlabConnectorConfig {
            label: label.to_string(),
            url: f.get("instanceUrl").cloned().unwrap_or_default(),
            token: f.get("token").cloned().unwrap_or_default(),
        }))
    }

    /// List all GitLab connectors for a company.
    pub fn list_gitlab_connectors(&self, company_slug: &str) -> Result<Vec<GitlabConnectorConfig>> {
        self.list_connector_labels(company_slug, &GITLAB)?
            .into_iter()
            .filter_map(|label| self.get_gitlab_connector(company_slug, &label).transpose())
            .collect()
    }

    /// Register or replace an O365 connector for a company (label-scoped).
    pub fn set_o365_connector(
        &self,
        company_slug: &str,
        config: &O365ConnectorConfig,
    ) -> Result<()> {
        let mut fields: Vec<(&str, Option<&str>)> = vec![("label", Some(config.label.as_str()))];
        match &config.auth {
            O365ConnectorAuth::ClientCredentials {
                tenant_id,
                client_id,
                client_secret,
            } => {
                fields.push(("authMode", Some("client_credentials")));
                fields.push(("tenantId", Some(tenant_id.as_str())));
                fields.push(("clientId", Some(client_id.as_str())));
                fields.push(("clientSecret", Some(client_secret.as_str())));
            }
            O365ConnectorAuth::Delegated {
                access_token,
                refresh_token,
            } => {
                fields.push(("authMode", Some("delegated")));
                fields.push(("token", Some(access_token.as_str())));
                fields.push(("refreshToken", refresh_token.as_deref()));
            }
        }
        fields.push(("userPrincipal", config.user_principal.as_deref()));
        fields.push(("customer", config.customer.as_deref()));

        self.write_connector(company_slug, &O365, Some(&config.label), &fields)
    }

    /// Register or replace a CalDAV connector for a company (label-scoped).
    pub fn set_caldav_connector(
        &self,
        company_slug: &str,
        config: &CaldavConnectorConfig,
    ) -> Result<()> {
        let mut fields: Vec<(&str, Option<&str>)> = vec![
            ("label", Some(config.label.as_str())),
            ("instanceUrl", Some(config.url.as_str())),
        ];
        match &config.auth {
            CaldavConnectorAuth::Basic { username, password } => {
                fields.push(("authMode", Some("basic")));
                fields.push(("username", Some(username.as_str())));
                fields.push(("password", Some(password.as_str())));
            }
            CaldavConnectorAuth::Bearer { token } => {
                fields.push(("authMode", Some("bearer")));
                fields.push(("token", Some(token.as_str())));
            }
        }
        fields.push(("calendarHome", config.calendar_home.as_deref()));
        fields.push(("customer", config.customer.as_deref()));

        self.write_connector(company_slug, &CALDAV, Some(&config.label), &fields)
    }

    /// Fetch a specific O365 connector by label.
    pub fn get_o365_connector(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<O365ConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &O365,
            Some(label),
            &[
                ("authMode", true),
                ("tenantId", false),
                ("clientId", false),
                ("clientSecret", false),
                ("token", false),
                ("refreshToken", false),
                ("userPrincipal", false),
                ("customer", false),
            ],
        )?;
        let Some(f) = fields else {
            return Ok(None);
        };
        let auth_mode = f.get("authMode").cloned().unwrap_or_default();
        let auth = match auth_mode.as_str() {
            "client_credentials" => O365ConnectorAuth::ClientCredentials {
                tenant_id: f.get("tenantId").cloned().unwrap_or_default(),
                client_id: f.get("clientId").cloned().unwrap_or_default(),
                client_secret: f.get("clientSecret").cloned().unwrap_or_default(),
            },
            _ => {
                let access_token = f.get("token").cloned().ok_or_else(|| {
                    ConfigGraphError::InvalidIri(
                        "o365 delegated connector has no access_token stored".into(),
                    )
                })?;
                O365ConnectorAuth::Delegated {
                    access_token,
                    refresh_token: f.get("refreshToken").cloned(),
                }
            }
        };
        Ok(Some(O365ConnectorConfig {
            label: label.to_string(),
            auth,
            user_principal: f.get("userPrincipal").cloned(),
            customer: f.get("customer").cloned(),
        }))
    }

    /// List all O365 connectors for a company.
    pub fn list_o365_connectors(&self, company_slug: &str) -> Result<Vec<O365ConnectorConfig>> {
        self.list_connector_labels(company_slug, &O365)?
            .into_iter()
            .filter_map(|label| self.get_o365_connector(company_slug, &label).transpose())
            .collect()
    }

    /// Fetch a specific CalDAV connector by label.
    pub fn get_caldav_connector(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<CaldavConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &CALDAV,
            Some(label),
            &[
                ("instanceUrl", true),
                ("authMode", true),
                ("username", false),
                ("password", false),
                ("token", false),
                ("calendarHome", false),
                ("customer", false),
            ],
        )?;
        let Some(f) = fields else {
            return Ok(None);
        };
        let auth_mode = f.get("authMode").cloned().unwrap_or_default();
        let auth = match auth_mode.as_str() {
            "basic" => CaldavConnectorAuth::Basic {
                username: f.get("username").cloned().unwrap_or_default(),
                password: f.get("password").cloned().unwrap_or_default(),
            },
            _ => CaldavConnectorAuth::Bearer {
                token: f.get("token").cloned().unwrap_or_default(),
            },
        };
        Ok(Some(CaldavConnectorConfig {
            label: label.to_string(),
            url: f.get("instanceUrl").cloned().unwrap_or_default(),
            auth,
            calendar_home: f.get("calendarHome").cloned(),
            customer: f.get("customer").cloned(),
        }))
    }

    /// List all CalDAV connectors for a company.
    pub fn list_caldav_connectors(&self, company_slug: &str) -> Result<Vec<CaldavConnectorConfig>> {
        self.list_connector_labels(company_slug, &CALDAV)?
            .into_iter()
            .filter_map(|label| self.get_caldav_connector(company_slug, &label).transpose())
            .collect()
    }

    /// Upsert a Matrix agent connector for a company.
    pub fn set_matrix_connector(
        &self,
        company_slug: &str,
        config: &MatrixConnectorConfig,
    ) -> Result<()> {
        self.write_connector(
            company_slug,
            &MATRIX,
            Some(&config.label),
            &[
                ("label", Some(config.label.as_str())),
                ("homeserverUrl", Some(config.homeserver_url.as_str())),
                ("accessToken", Some(config.access_token.as_str())),
                ("deviceId", config.device_id.as_deref()),
                ("userId", config.user_id.as_deref()),
            ],
        )
    }

    /// Fetch a specific Matrix connector by label.
    pub fn get_matrix_connector(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<MatrixConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &MATRIX,
            Some(label),
            &[
                ("homeserverUrl", true),
                ("accessToken", true),
                ("deviceId", false),
                ("userId", false),
            ],
        )?;
        Ok(fields.map(|f| MatrixConnectorConfig {
            label: label.to_string(),
            homeserver_url: f.get("homeserverUrl").cloned().unwrap_or_default(),
            access_token: f.get("accessToken").cloned().unwrap_or_default(),
            device_id: f.get("deviceId").cloned(),
            user_id: f.get("userId").cloned(),
        }))
    }

    /// List all Matrix connectors for a company.
    pub fn list_matrix_connectors(&self, company_slug: &str) -> Result<Vec<MatrixConnectorConfig>> {
        self.list_connector_labels(company_slug, &MATRIX)?
            .into_iter()
            .filter_map(|label| self.get_matrix_connector(company_slug, &label).transpose())
            .collect()
    }

    /// Upsert an SMTP agent connector for a company.
    pub fn set_smtp_connector(
        &self,
        company_slug: &str,
        config: &SmtpConnectorConfig,
    ) -> Result<()> {
        let port_str = config.port.to_string();
        let tls_str = match config.tls {
            SmtpTlsMode::None => "none",
            SmtpTlsMode::Starttls => "starttls",
            SmtpTlsMode::Tls => "tls",
        };
        self.write_connector(
            company_slug,
            &SMTP,
            Some(&config.label),
            &[
                ("label", Some(config.label.as_str())),
                ("smtpHost", Some(config.host.as_str())),
                ("smtpPort", Some(port_str.as_str())),
                ("fromAddress", Some(config.from_address.as_str())),
                ("smtpTls", Some(tls_str)),
                ("smtpUsername", config.username.as_deref()),
                ("smtpPassword", config.password.as_deref()),
            ],
        )
    }

    /// Fetch a specific SMTP connector by label.
    pub fn get_smtp_connector(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<SmtpConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &SMTP,
            Some(label),
            &[
                ("smtpHost", true),
                ("smtpPort", true),
                ("fromAddress", true),
                ("smtpTls", true),
                ("smtpUsername", false),
                ("smtpPassword", false),
            ],
        )?;
        let ns = self.connector_namespace(&SMTP);
        fields
            .map(|f| {
                let port = parse_declared_field(&ns, "smtpPort", f.get("smtpPort"), 587u16)?;
                let tls = match f.get("smtpTls").map(String::as_str) {
                    Some("tls") => SmtpTlsMode::Tls,
                    Some("starttls") => SmtpTlsMode::Starttls,
                    _ => SmtpTlsMode::None,
                };
                Ok(SmtpConnectorConfig {
                    label: label.to_string(),
                    host: f.get("smtpHost").cloned().unwrap_or_default(),
                    port,
                    from_address: f.get("fromAddress").cloned().unwrap_or_default(),
                    tls,
                    username: f.get("smtpUsername").cloned(),
                    password: f.get("smtpPassword").cloned(),
                })
            })
            .transpose()
    }

    /// List all SMTP connectors for a company.
    pub fn list_smtp_connectors(&self, company_slug: &str) -> Result<Vec<SmtpConnectorConfig>> {
        self.list_connector_labels(company_slug, &SMTP)?
            .into_iter()
            .filter_map(|label| self.get_smtp_connector(company_slug, &label).transpose())
            .collect()
    }

    /// Upsert a VectorStore connector for a company.
    pub fn set_vector_store_connector(
        &self,
        company_slug: &str,
        config: &VectorStoreConnectorConfig,
    ) -> Result<()> {
        let kind_str = match config.kind {
            VectorStoreKind::Pgvector => "pgvector",
            VectorStoreKind::InMemory => "in_memory",
            VectorStoreKind::Chroma => "chroma",
        };
        // contreforts-kg#8: before anything is written, not after.
        validate_vector_store_geometry(config)?;
        // contreforts-kg#9, same principle: at save time there is an operator
        // present to be told, at query time there is only an empty answer.
        if config.kind == VectorStoreKind::Chroma {
            validate_chroma_fields(config)?;
        }
        let dimension_str = config.dimension.to_string();
        self.write_connector(
            company_slug,
            &VECTOR_STORE,
            Some(&config.label),
            &[
                ("label", Some(config.label.as_str())),
                ("vectorStoreKind", Some(kind_str)),
                ("instanceUrl", config.url.as_deref()),
                ("tableName", config.table.as_deref()),
                ("dimension", Some(dimension_str.as_str())),
                ("columnType", Some(config.column_type.as_str())),
                // Chroma's two (contreforts-kg#9). `None` skips the triple, so
                // a pgvector store stores neither.
                ("collectionName", config.collection.as_deref()),
                // The NAME of a secret, not a secret -- so unlike `adminUrl`
                // below it is read back, and an operator can see which variable
                // a store is waiting on.
                ("credentialRef", config.credential_ref.as_deref()),
                // Written, never read back -- see the field's own doc comment
                // and `admin_url_is_write_only`. `None` skips the triple
                // entirely rather than storing an empty string.
                ("adminUrl", config.admin_url.as_deref()),
            ],
        )
    }

    /// Fetch a specific VectorStore connector by label.
    pub fn get_vector_store_connector(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<VectorStoreConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &VECTOR_STORE,
            Some(label),
            &[
                ("vectorStoreKind", true),
                ("dimension", true),
                ("instanceUrl", false),
                ("tableName", false),
                // Optional on read, unlike on write: a graph written before
                // contreforts-kg#8 has no such triple, and its absence means
                // `vector` (see `parse_vector_store_column_type`).
                ("columnType", false),
                // Chroma's two (contreforts-kg#9), optional for the same
                // reason: no pgvector or in-memory store has ever stored them.
                ("collectionName", false),
                ("credentialRef", false),
            ],
        )?;
        let ns = self.connector_namespace(&VECTOR_STORE);
        fields
            .map(|f| {
                let dimension = parse_declared_field(&ns, "dimension", f.get("dimension"), 0u32)?;
                Ok(VectorStoreConnectorConfig {
                    label: label.to_string(),
                    kind: parse_vector_store_kind(f.get("vectorStoreKind").map(String::as_str)),
                    url: f.get("instanceUrl").cloned(),
                    table: f.get("tableName").cloned(),
                    dimension,
                    column_type: parse_vector_store_column_type(
                        f.get("columnType").map(String::as_str),
                    ),
                    collection: f.get("collectionName").cloned(),
                    // Read back, unlike `admin_url` below, because it is the
                    // name of a secret and not one -- see the field's doc.
                    credential_ref: f.get("credentialRef").cloned(),
                    // Deliberately NOT read from the graph: `adminUrl` is a DDL
                    // credential (contreforts/contreforts-workspace#4). Not
                    // requested in the field list above, so it is not fetched
                    // at all -- this cannot become a redaction someone forgets
                    // to apply. Whoever needs it reads it by an explicit,
                    // separate path.
                    admin_url: None,
                })
            })
            .transpose()
    }

    /// List all VectorStore connectors for a company.
    /// Read a vector store's **DDL credential**, the one thing
    /// `get_vector_store_connector` deliberately does not return
    /// (contreforts/contreforts-workspace#4).
    ///
    /// A separate method rather than a field on the config, so that reading a
    /// store to display it and reading it to provision a table are different
    /// calls. `get_vector_store_connector` never fetches this triple at all,
    /// which is stronger than redacting it: there is no code path where
    /// forgetting to redact leaks it.
    ///
    /// `Ok(None)` covers both "no such connector" and "configured without an
    /// admin URL". Both mean the same thing to a caller — this store cannot be
    /// provisioned — and distinguishing them here would only invite a caller to
    /// treat one as an error.
    pub fn get_vector_store_admin_url(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<String>> {
        let fields = self.fetch_connector(
            company_slug,
            &VECTOR_STORE,
            Some(label),
            &[("adminUrl", false)],
        )?;
        Ok(fields.and_then(|f| f.get("adminUrl").cloned()))
    }

    pub fn list_vector_store_connectors(
        &self,
        company_slug: &str,
    ) -> Result<Vec<VectorStoreConnectorConfig>> {
        self.list_connector_labels(company_slug, &VECTOR_STORE)?
            .into_iter()
            .filter_map(|label| {
                self.get_vector_store_connector(company_slug, &label)
                    .transpose()
            })
            .collect()
    }

    // ── Stalwart sidecar connector CRUD ───────────────────────────────────────

    /// Upsert a Stalwart sidecar connector for a company.
    pub fn set_stalwart_connector(
        &self,
        company_slug: &str,
        config: &StalwartConnectorConfig,
    ) -> Result<()> {
        let listen_port_str = config.listen_port.to_string();
        let smtp_local_port_str = config.smtp_local_port.to_string();
        let smtp_relay_port_str = config.smtp_relay_port.to_string();
        let ollama_timeout_str = config.ollama_timeout_secs.to_string();
        self.write_connector(
            company_slug,
            &STALWART,
            Some(&config.label),
            &[
                ("label", Some(config.label.as_str())),
                ("jmapBaseUrl", Some(config.jmap_base_url.as_str())),
                ("adminUser", Some(config.admin_user.as_str())),
                ("adminPass", Some(config.admin_pass.as_str())),
                ("listenPort", Some(listen_port_str.as_str())),
                ("stateDir", Some(config.state_dir.as_str())),
                ("dbPath", Some(config.db_path.as_str())),
                ("smtpLocalHost", Some(config.smtp_local_host.as_str())),
                ("smtpLocalPort", Some(smtp_local_port_str.as_str())),
                ("smtpRelayHost", config.smtp_relay_host.as_deref()),
                ("smtpRelayPort", Some(smtp_relay_port_str.as_str())),
                ("imipAnchorDomain", Some(config.imip_anchor_domain.as_str())),
                ("ollamaUrl", Some(config.ollama_url.as_str())),
                ("ollamaModel", Some(config.ollama_model.as_str())),
                ("ollamaTimeoutSecs", Some(ollama_timeout_str.as_str())),
                ("customer", config.customer.as_deref()),
            ],
        )
    }

    /// Fetch a specific Stalwart connector by label.
    pub fn get_stalwart_connector(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<StalwartConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &STALWART,
            Some(label),
            &[
                ("jmapBaseUrl", true),
                ("adminUser", true),
                ("adminPass", true),
                ("listenPort", true),
                ("stateDir", true),
                ("dbPath", true),
                ("smtpLocalHost", true),
                ("smtpLocalPort", true),
                ("smtpRelayHost", false),
                ("smtpRelayPort", true),
                ("imipAnchorDomain", true),
                ("ollamaUrl", true),
                ("ollamaModel", true),
                ("ollamaTimeoutSecs", true),
                ("customer", false),
            ],
        )?;
        let ns = self.connector_namespace(&STALWART);
        fields
            .map(|f| {
                let listen_port =
                    parse_declared_field(&ns, "listenPort", f.get("listenPort"), 8080u16)?;
                let smtp_local_port =
                    parse_declared_field(&ns, "smtpLocalPort", f.get("smtpLocalPort"), 25u16)?;
                let smtp_relay_port =
                    parse_declared_field(&ns, "smtpRelayPort", f.get("smtpRelayPort"), 25u16)?;
                let ollama_timeout_secs = parse_declared_field(
                    &ns,
                    "ollamaTimeoutSecs",
                    f.get("ollamaTimeoutSecs"),
                    30u64,
                )?;
                Ok(StalwartConnectorConfig {
                    label: label.to_string(),
                    jmap_base_url: f.get("jmapBaseUrl").cloned().unwrap_or_default(),
                    admin_user: f.get("adminUser").cloned().unwrap_or_default(),
                    admin_pass: f.get("adminPass").cloned().unwrap_or_default(),
                    listen_port,
                    state_dir: f.get("stateDir").cloned().unwrap_or_default(),
                    db_path: f.get("dbPath").cloned().unwrap_or_default(),
                    smtp_local_host: f.get("smtpLocalHost").cloned().unwrap_or_default(),
                    smtp_local_port,
                    smtp_relay_host: f.get("smtpRelayHost").cloned(),
                    smtp_relay_port,
                    imip_anchor_domain: f.get("imipAnchorDomain").cloned().unwrap_or_default(),
                    ollama_url: f.get("ollamaUrl").cloned().unwrap_or_default(),
                    ollama_model: f.get("ollamaModel").cloned().unwrap_or_default(),
                    ollama_timeout_secs,
                    customer: f.get("customer").cloned(),
                })
            })
            .transpose()
    }

    /// List all Stalwart connectors for a company.
    pub fn list_stalwart_connectors(
        &self,
        company_slug: &str,
    ) -> Result<Vec<StalwartConnectorConfig>> {
        self.list_connector_labels(company_slug, &STALWART)?
            .into_iter()
            .filter_map(|label| {
                self.get_stalwart_connector(company_slug, &label)
                    .transpose()
            })
            .collect()
    }

    // ── Visio connector CRUD ──────────────────────────────────────────────────

    /// Upsert a Visio (Element Call + Kutt) connector for a company.
    pub fn set_visio_connector(
        &self,
        company_slug: &str,
        config: &VisioConnectorConfig,
    ) -> Result<()> {
        let listen_port_str = config.listen_port.to_string();
        self.write_connector(
            company_slug,
            &VISIO,
            Some(&config.label),
            &[
                ("label", Some(config.label.as_str())),
                ("listenPort", Some(listen_port_str.as_str())),
                ("kuttBaseUrl", Some(config.kutt_base_url.as_str())),
                ("kuttApiKey", Some(config.kutt_api_key.as_str())),
                ("serviceApiKey", Some(config.service_api_key.as_str())),
                ("customer", config.customer.as_deref()),
            ],
        )
    }

    /// Fetch a specific Visio connector by label.
    pub fn get_visio_connector(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<VisioConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &VISIO,
            Some(label),
            &[
                ("listenPort", true),
                ("kuttBaseUrl", true),
                ("kuttApiKey", true),
                ("serviceApiKey", true),
                ("customer", false),
            ],
        )?;
        let ns = self.connector_namespace(&VISIO);
        fields
            .map(|f| {
                let listen_port =
                    parse_declared_field(&ns, "listenPort", f.get("listenPort"), 8080u16)?;
                Ok(VisioConnectorConfig {
                    label: label.to_string(),
                    listen_port,
                    kutt_base_url: f.get("kuttBaseUrl").cloned().unwrap_or_default(),
                    kutt_api_key: f.get("kuttApiKey").cloned().unwrap_or_default(),
                    service_api_key: f.get("serviceApiKey").cloned().unwrap_or_default(),
                    customer: f.get("customer").cloned(),
                })
            })
            .transpose()
    }

    /// List all Visio connectors for a company.
    pub fn list_visio_connectors(&self, company_slug: &str) -> Result<Vec<VisioConnectorConfig>> {
        self.list_connector_labels(company_slug, &VISIO)?
            .into_iter()
            .filter_map(|label| self.get_visio_connector(company_slug, &label).transpose())
            .collect()
    }

    // ── CISO Assistant connector CRUD (contreforts/contreforts-kg#7) ───────────

    /// Upsert a CISO Assistant connector for a company.
    ///
    /// The three stored field names are the declaration's own local names
    /// (`contreforts-connector-ciso-assistant/declaration.ttl`), not this struct's Rust field
    /// names, which is what `contreforts:configField` exists to state: `url` and `token` are
    /// annotated there, `label` is not because it is identity.
    pub fn set_ciso_assistant_connector(
        &self,
        company_slug: &str,
        config: &CisoAssistantConnectorConfig,
    ) -> Result<()> {
        self.write_connector(
            company_slug,
            &CISO_ASSISTANT,
            Some(&config.label),
            &[
                ("label", Some(config.label.as_str())),
                ("instanceUrl", Some(config.url.as_str())),
                ("token", Some(config.token.as_str())),
            ],
        )
    }

    /// Fetch a specific CISO Assistant connector by label.
    pub fn get_ciso_assistant_connector(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<CisoAssistantConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &CISO_ASSISTANT,
            Some(label),
            &[("instanceUrl", true), ("token", true)],
        )?;
        Ok(fields.map(|f| CisoAssistantConnectorConfig {
            label: label.to_string(),
            url: f.get("instanceUrl").cloned().unwrap_or_default(),
            token: f.get("token").cloned().unwrap_or_default(),
        }))
    }

    /// List all CISO Assistant connectors for a company.
    pub fn list_ciso_assistant_connectors(
        &self,
        company_slug: &str,
    ) -> Result<Vec<CisoAssistantConnectorConfig>> {
        self.list_connector_labels(company_slug, &CISO_ASSISTANT)?
            .into_iter()
            .filter_map(|label| {
                self.get_ciso_assistant_connector(company_slug, &label)
                    .transpose()
            })
            .collect()
    }

    // ── Text-mirror connector CRUD (contreforts/contreforts-kg#10) ─────────────

    /// Upsert a text-mirror connector for a company.
    pub fn set_text_mirror_connector(
        &self,
        company_slug: &str,
        config: &TextMirrorConnectorConfig,
    ) -> Result<()> {
        let max_documents = config.max_documents.to_string();
        let max_excerpts = config.max_excerpts_per_document.to_string();
        self.write_connector(
            company_slug,
            &TEXT_MIRROR,
            Some(&config.label),
            &[
                ("label", Some(config.label.as_str())),
                ("mirrorRoot", Some(config.mirror_root.as_str())),
                ("maxDocuments", Some(max_documents.as_str())),
                ("maxExcerptsPerDocument", Some(max_excerpts.as_str())),
            ],
        )
    }

    /// Fetch a specific text-mirror connector by label.
    ///
    /// The two bounds have no default here, unlike (say) visio's `listen_port`. A default bound
    /// is one nobody chose, and the case it guards against -- an assistant asking for `.` and
    /// receiving the corpus -- is exactly the case where nobody thought about it. A stored
    /// value that fails to parse is an error, not a silent fallback.
    pub fn get_text_mirror_connector(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<TextMirrorConnectorConfig>> {
        let fields = self.fetch_connector(
            company_slug,
            &TEXT_MIRROR,
            Some(label),
            &[
                ("mirrorRoot", true),
                ("maxDocuments", true),
                ("maxExcerptsPerDocument", true),
            ],
        )?;
        let ns = self.connector_namespace(&TEXT_MIRROR);
        fields
            .map(|f| {
                let max_documents =
                    parse_declared_field(&ns, "maxDocuments", f.get("maxDocuments"), 0u32)?;
                let max_excerpts_per_document = parse_declared_field(
                    &ns,
                    "maxExcerptsPerDocument",
                    f.get("maxExcerptsPerDocument"),
                    0u32,
                )?;
                Ok(TextMirrorConnectorConfig {
                    label: label.to_string(),
                    mirror_root: f.get("mirrorRoot").cloned().unwrap_or_default(),
                    max_documents,
                    max_excerpts_per_document,
                })
            })
            .transpose()
    }

    /// List all text-mirror connectors for a company.
    pub fn list_text_mirror_connectors(
        &self,
        company_slug: &str,
    ) -> Result<Vec<TextMirrorConnectorConfig>> {
        self.list_connector_labels(company_slug, &TEXT_MIRROR)?
            .into_iter()
            .filter_map(|label| {
                self.get_text_mirror_connector(company_slug, &label)
                    .transpose()
            })
            .collect()
    }

    // ── KG instance resolution (contreforts-workspace#58 D5 / D8 part 1; #18 Q5) ──
    //
    // The three-way branching below -- a named label resolves or errors; no label with exactly
    // one registered instance resolves to it; no label with more than one is a named ambiguity
    // error -- is shared by two callers that must never drift apart from each other:
    // `resolve_kg_instance_label` (a `KnowledgeBaseConfig` write, which tolerates zero
    // registered instances as "no association yet", because it is only recording a link) and
    // `discover_kg_instance` (a consumer asking for an instance to actually open a store, which
    // has no use for "no instance" -- none existing is a real failure there, not an empty
    // success). Factored into one private helper, [`Self::lookup_kg_instance`], so the rule
    // lives in exactly one place; each caller supplies only its own error wording and its own
    // zero-registered-instances behaviour on top.

    /// Shared resolution match (see the section comment above): resolves an optional KG instance
    /// label against every currently registered instance. Callers translate
    /// [`InstanceLookup::NotRegistered`] and [`InstanceLookup::Ambiguous`] into their own named
    /// errors, and decide for themselves what to do with [`InstanceLookup::NoneRegistered`].
    fn lookup_kg_instance(&self, label: Option<&str>) -> Result<InstanceLookup> {
        match label {
            Some(label) => match self.get_kg_instance(label)? {
                Some(instance) => Ok(InstanceLookup::Found(instance)),
                None => Ok(InstanceLookup::NotRegistered),
            },
            None => {
                let mut instances = self.list_kg_instances()?;
                match instances.len() {
                    0 => Ok(InstanceLookup::NoneRegistered),
                    1 => Ok(InstanceLookup::Found(instances.remove(0))),
                    n => Ok(InstanceLookup::Ambiguous(n)),
                }
            }
        }
    }

    // ── KnowledgeBase CRUD ────────────────────────────────────────────────────

    /// Resolve `kg_instance_label` to a concrete, registered instance label, or `None` when no
    /// instance is registered at all (contreforts-workspace#58 D5; see the field's own doc
    /// comment on [`KnowledgeBaseConfig::kg_instance_label`] for the full three-way rule).
    /// `kb_label` is only used to name the offending KB in an error. Shares its branching with
    /// [`Self::discover_kg_instance`] via [`Self::lookup_kg_instance`] -- see the section comment
    /// above this method.
    fn resolve_kg_instance_label(
        &self,
        kb_label: &str,
        kg_instance_label: &Option<String>,
    ) -> Result<Option<String>> {
        match self.lookup_kg_instance(kg_instance_label.as_deref())? {
            InstanceLookup::Found(instance) => Ok(Some(instance.label)),
            InstanceLookup::NotRegistered => Err(ConfigGraphError::kb_instance_unregistered(
                kb_label,
                kg_instance_label
                    .as_deref()
                    .expect("NotRegistered is only returned by lookup_kg_instance for Some(label)"),
            )),
            InstanceLookup::NoneRegistered => Ok(None),
            InstanceLookup::Ambiguous(n) => {
                Err(ConfigGraphError::kg_instance_ambiguous(kb_label, n))
            }
        }
    }

    /// Resolve which registered `contreforts-kg` data instance a consumer should open
    /// (contreforts-workspace#58 D8, part 1; #18 Q5: "consumers resolve an instance from config
    /// by label, with a default for single-instance deployments"). Shares its three-way
    /// branching with [`Self::resolve_kg_instance_label`] via [`Self::lookup_kg_instance`] -- see
    /// the section comment above -- but diverges on the zero-registered-instances case: this is
    /// a consumer asking for an instance *to use*, so with nothing registered at all there is
    /// nothing useful to return, and this returns a named error rather than the `Ok(None)` a
    /// `KnowledgeBaseConfig` write can afford (ruling 1 on contreforts-workspace#58's D8 part 1
    /// task).
    pub fn discover_kg_instance(&self, label: Option<&str>) -> Result<KgInstanceConfig> {
        match self.lookup_kg_instance(label)? {
            InstanceLookup::Found(instance) => Ok(instance),
            InstanceLookup::NotRegistered => Err(
                ConfigGraphError::kg_instance_discovery_unregistered(label.expect(
                    "NotRegistered is only returned by lookup_kg_instance for Some(label)",
                )),
            ),
            InstanceLookup::NoneRegistered => {
                Err(ConfigGraphError::kg_instance_discovery_none_registered())
            }
            InstanceLookup::Ambiguous(n) => {
                Err(ConfigGraphError::kg_instance_discovery_ambiguous(n))
            }
        }
    }

    /// Upsert a KnowledgeBase for a company.
    ///
    /// Enforces D5's first invariant (contreforts-workspace#58, comment 7969; #18 Q3): once
    /// `config.kg_instance_label` resolves to a concrete, registered instance (see
    /// [`Self::resolve_kg_instance_label`]), a `config.graph` that does not fall under that
    /// instance's assigned IRI prefix is rejected before anything is written (see
    /// [`ConfigGraphError::kb_graph_prefix_violation`]).
    pub fn set_knowledge_base(
        &self,
        company_slug: &str,
        config: &KnowledgeBaseConfig,
    ) -> Result<()> {
        self.require_company(company_slug)?;

        let resolved_instance =
            self.resolve_kg_instance_label(&config.label, &config.kg_instance_label)?;

        if let (Some(instance_label), Some(graph)) = (&resolved_instance, &config.graph) {
            let instance = self
                .get_kg_instance(instance_label)?
                .expect("just resolved to a registered instance");
            if !graph.starts_with(&instance.iri_prefix) {
                return Err(ConfigGraphError::kb_graph_prefix_violation(
                    &config.label,
                    graph,
                    instance_label,
                ));
            }
        }

        let kb_iri = namespaces::knowledge_base_iri(company_slug, &config.label);
        let kb_node = self.node(&kb_iri)?;
        let company_node = self.node(&namespaces::company_iri(company_slug))?;

        remove_subject_from_named_graph(self.store, &kb_node, &self.graph)?;

        self.write_type(&kb_node, &format!("{CORE_NS}KnowledgeBase"))?;
        self.write_literal(&kb_node, &format!("{CORE_NS}label"), &config.label, None)?;
        if let Some(graph) = &config.graph {
            self.write_literal(&kb_node, &format!("{CORE_NS}graphIri"), graph, None)?;
        }
        if let Some(instance_label) = &resolved_instance {
            self.write_literal(
                &kb_node,
                &format!("{CORE_NS}kgInstanceLabel"),
                instance_label,
                None,
            )?;
        }
        self.write_literal(
            &kb_node,
            &format!("{CORE_NS}vectorStoreLabel"),
            &config.vector_store_label,
            None,
        )?;

        self.write_triple(
            &company_node,
            &format!("{CORE_NS}hasKnowledgeBase"),
            Term::NamedNode(kb_node),
        )
    }

    /// Fetch a specific KnowledgeBase by label.
    pub fn get_knowledge_base(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<KnowledgeBaseConfig>> {
        let kb_iri = namespaces::knowledge_base_iri(company_slug, label);
        let sparql = format!(
            "SELECT ?graph ?vsLabel ?instLabel WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               <{kb_iri}> a <{CORE_NS}KnowledgeBase> ; \
                          <{CORE_NS}vectorStoreLabel> ?vsLabel . \
               OPTIONAL {{ <{kb_iri}> <{CORE_NS}graphIri> ?graph }} \
               OPTIONAL {{ <{kb_iri}> <{CORE_NS}kgInstanceLabel> ?instLabel }} \
             }} }}"
        );
        let rows = self.store.select(&sparql)?;
        match rows.first() {
            None => Ok(None),
            Some(row) => Ok(Some(KnowledgeBaseConfig {
                label: label.to_string(),
                kg_instance_label: col(row, "instLabel"),
                graph: col(row, "graph"),
                vector_store_label: col(row, "vsLabel").unwrap_or_default(),
            })),
        }
    }

    /// List all KnowledgeBases for a company.
    pub fn list_knowledge_bases(&self, company_slug: &str) -> Result<Vec<KnowledgeBaseConfig>> {
        let company_iri = namespaces::company_iri(company_slug);
        let sparql = format!(
            "SELECT ?label ?graph ?vsLabel ?instLabel WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               <{company_iri}> <{CORE_NS}hasKnowledgeBase> ?kb . \
               ?kb a <{CORE_NS}KnowledgeBase> ; \
                   <{CORE_NS}label> ?label ; \
                   <{CORE_NS}vectorStoreLabel> ?vsLabel . \
               OPTIONAL {{ ?kb <{CORE_NS}graphIri> ?graph }} \
               OPTIONAL {{ ?kb <{CORE_NS}kgInstanceLabel> ?instLabel }} \
             }} }}"
        );
        self.store
            .select(&sparql)?
            .into_iter()
            .map(|row| {
                Ok(KnowledgeBaseConfig {
                    label: col(&row, "label").unwrap_or_default(),
                    kg_instance_label: col(&row, "instLabel"),
                    graph: col(&row, "graph"),
                    vector_store_label: col(&row, "vsLabel").unwrap_or_default(),
                })
            })
            .collect()
    }

    /// Remove a KnowledgeBase and the company's link to it.
    ///
    /// D9 (contreforts-workspace#58; #18 Q4, "wipe is not delete"): deleting a KB's *definition*
    /// is the rare, explicit, referentially-guarded half of the split -- unlike wiping an
    /// instance's *data* (`contreforts_kg::GraphStore::wipe`, routine, never touches this store),
    /// deleting a definition that something else still names would leave that something silently
    /// pointing at nothing. Refuses, before removing anything, when:
    /// - `(company_slug, label)` names no registered KB at all (a named error, never a silent
    ///   `Ok(())` indistinguishable from a real deletion -- see
    ///   [`ConfigGraphError::KnowledgeBaseUnregistered`]);
    /// - a connector of any of the eleven kinds still targets it via
    ///   [`Self::set_connector_target_kb`] (checked across every kind and every registered label,
    ///   singleton and label-scoped alike -- see
    ///   [`ConfigGraphError::KbDeleteBlockedByConnector`]);
    /// - an `AgentConfig` still names it via `knowledge_base_label` -- `Agent` is not a connector
    ///   kind, so it is checked as its own case (see
    ///   [`ConfigGraphError::KbDeleteBlockedByAgent`]).
    ///
    /// Every check runs, and any refusal returns, before a single triple is removed -- a refused
    /// delete changes nothing, rather than rolling back a partial removal.
    pub fn remove_knowledge_base(&self, company_slug: &str, label: &str) -> Result<()> {
        if self.get_knowledge_base(company_slug, label)?.is_none() {
            return Err(ConfigGraphError::knowledge_base_unregistered(
                company_slug,
                label,
            ));
        }

        if let Some((connector_kind, connector_label)) =
            self.find_connector_targeting_kb(company_slug, label)?
        {
            return Err(ConfigGraphError::kb_delete_blocked_by_connector(
                label,
                connector_kind,
                connector_label.as_deref(),
            ));
        }

        if let Some(agent_label) = self.find_agent_using_kb(company_slug, label)? {
            return Err(ConfigGraphError::kb_delete_blocked_by_agent(
                label,
                &agent_label,
            ));
        }

        let kb_iri = namespaces::knowledge_base_iri(company_slug, label);
        let kb_node = self.node(&kb_iri)?;
        let company_node = self.node(&namespaces::company_iri(company_slug))?;
        let has_kb_pred = self.node(&format!("{CORE_NS}hasKnowledgeBase"))?;

        remove_subject_from_named_graph(self.store, &kb_node, &self.graph)?;
        self.store.remove_quad(
            &company_node,
            &has_kb_pred,
            &Term::NamedNode(kb_node),
            &self.graph,
        )?;
        Ok(())
    }

    /// The `(kind, label)` of a connector in `company_slug` whose Target-KB link
    /// (`set_connector_target_kb`) names `kb_label`, if any -- checked across every one of the
    /// eleven connector kinds, singleton and label-scoped alike (contreforts-workspace#58 D9).
    /// `label` is `None` for a singleton connector kind (e.g. `pennylane`), which has no label of
    /// its own; for a label-scoped kind, every currently-registered label of that kind is
    /// checked via [`Self::list_connector_labels`], so a connector this KB was never linked to at
    /// all is never mistaken for one that was.
    fn find_connector_targeting_kb(
        &self,
        company_slug: &str,
        kb_label: &str,
    ) -> Result<Option<(&'static str, Option<String>)>> {
        for descriptor in connector_descriptors() {
            if descriptor.singleton {
                if self
                    .get_connector_target_kb(company_slug, descriptor.kind, None)?
                    .as_deref()
                    == Some(kb_label)
                {
                    return Ok(Some((descriptor.kind, None)));
                }
                continue;
            }
            for label in self.list_connector_labels(company_slug, descriptor)? {
                if self
                    .get_connector_target_kb(company_slug, descriptor.kind, Some(&label))?
                    .as_deref()
                    == Some(kb_label)
                {
                    return Ok(Some((descriptor.kind, Some(label))));
                }
            }
        }
        Ok(None)
    }

    /// The label of an `AgentConfig` in `company_slug` whose `knowledge_base_label` names
    /// `kb_label`, if any (contreforts-workspace#58 D9). `Agent` is not a connector kind, so this
    /// is a separate check from [`Self::find_connector_targeting_kb`] rather than folded into
    /// it -- exactly the scope D5's own write-time guard originally missed for `Agent` (see
    /// `tests/kb_reference_guard.rs`'s review addendum), reproduced here one level up at delete
    /// time were it not checked on its own.
    fn find_agent_using_kb(&self, company_slug: &str, kb_label: &str) -> Result<Option<String>> {
        Ok(self
            .list_agents(company_slug)?
            .into_iter()
            .find(|agent| agent.knowledge_base_label == kb_label)
            .map(|agent| agent.label))
    }

    // ── KG Instance CRUD (contreforts-workspace#58 D4) ───────────────────────
    //
    // A KG instance record is *configuration* -- it names, and stores, the independently
    // assigned IRI prefix a `contreforts-kg` data instance builds its entity IRIs from
    // (`contreforts_kg::namespaces::InstanceNamespace`). Global, not company-scoped (ruling 2):
    // one instance holds many companies' data. Its own subject IRI is a plain, hand-entered
    // config-graph IRI (`{DATA_NS}kg-instance/{label}`) -- it is not, and must never become, one
    // of the entity/instance-data IRIs re-prefixed by instance assignment (comment 7936's
    // table); `tests/config_iri_invariance.rs` pins the five builders that must stay rooted at
    // the fixed `DATA_NS`, and this record's own subject follows the same rule for the same
    // reason: it is itself hand-entered, not re-derivable by a sync.

    /// Register a new KG instance, or idempotently re-register the exact same
    /// `(label, iri_prefix)` pair. Enforces uniqueness on **both** fields, independently
    /// (contreforts-workspace#58 D4, ruling 1):
    ///
    /// - a different, already-registered instance must not share this `label` (ambiguous
    ///   resolution by label, contreforts-workspace#18 Q5), rejected with
    ///   [`ConfigGraphError::KgInstanceLabelConflict`];
    /// - a different, already-registered instance must not share this `iri_prefix` (silently
    ///   merges two instances' entity data into one IRI space), rejected with
    ///   [`ConfigGraphError::KgInstancePrefixConflict`].
    ///
    /// Renaming an existing instance is a distinct, dedicated operation --
    /// [`Self::rename_kg_instance`] -- not a second call to this method with a new label.
    ///
    /// A third uniqueness check (contreforts-workspace#58 D8, part 1) applies whenever
    /// `config.datadir` is `Some(..)`: a different, already-registered instance must not already
    /// claim that same datadir, rejected with [`ConfigGraphError::KgInstanceDatadirConflict`] --
    /// two instances sharing a datadir would interleave their writes into one physical Oxigraph
    /// store, corrupting both silently. An instance registered with `datadir: None` claims
    /// nothing and so can never collide on this check.
    pub fn set_kg_instance(&self, config: &KgInstanceConfig) -> Result<()> {
        if let Some(existing) = self.get_kg_instance(&config.label)?
            && existing.iri_prefix != config.iri_prefix
        {
            return Err(ConfigGraphError::KgInstanceLabelConflict {
                label: config.label.clone(),
                existing_prefix: existing.iri_prefix,
            });
        }
        if let Some(other_label) = self.label_using_prefix(&config.iri_prefix)?
            && other_label != config.label
        {
            return Err(ConfigGraphError::KgInstancePrefixConflict {
                prefix: config.iri_prefix.clone(),
                existing_label: other_label,
            });
        }
        if let Some(datadir) = &config.datadir
            && let Some(other_label) = self.label_using_datadir(datadir)?
            && other_label != config.label
        {
            return Err(ConfigGraphError::KgInstanceDatadirConflict {
                datadir: datadir.clone(),
                existing_label: other_label,
            });
        }

        let iri = kg_instance_iri(&config.label);
        let node = self.node(&iri)?;
        remove_subject_from_named_graph(self.store, &node, &self.graph)?;
        self.write_type(&node, &format!("{CORE_NS}KgInstance"))?;
        self.write_literal(&node, &format!("{CORE_NS}label"), &config.label, None)?;
        self.write_literal(
            &node,
            &format!("{CORE_NS}iriPrefix"),
            &config.iri_prefix,
            None,
        )?;
        if let Some(datadir) = &config.datadir {
            self.write_literal(&node, &format!("{CORE_NS}datadir"), datadir, None)?;
        }
        Ok(())
    }

    /// Fetch a single KG instance by label, or `None` if not registered.
    ///
    /// `datadir` is read with `OPTIONAL` (contreforts-workspace#58 D8, part 1) rather than a
    /// plain join -- see [`KgInstanceConfig::datadir`]'s own doc comment for why a strict join
    /// here would silently make any instance predating the field invisible.
    pub fn get_kg_instance(&self, label: &str) -> Result<Option<KgInstanceConfig>> {
        let iri = kg_instance_iri(label);
        let sparql = format!(
            "SELECT ?prefix ?datadir WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               <{iri}> a <{CORE_NS}KgInstance> ; <{CORE_NS}iriPrefix> ?prefix . \
               OPTIONAL {{ <{iri}> <{CORE_NS}datadir> ?datadir }} \
             }} }}"
        );
        let rows = self.store.select(&sparql)?;
        match rows.first() {
            None => Ok(None),
            Some(row) => Ok(Some(KgInstanceConfig {
                label: label.to_string(),
                iri_prefix: col(row, "prefix")
                    .ok_or_else(|| ConfigGraphError::InvalidIri("missing iriPrefix".into()))?,
                datadir: col(row, "datadir"),
            })),
        }
    }

    /// Return every registered KG instance.
    ///
    /// `datadir` is read with `OPTIONAL` (contreforts-workspace#58 D8, part 1), exactly as
    /// [`Self::get_kg_instance`] does, and for the same reason -- every registered instance must
    /// come back here whether or not it carries a datadir. `contreforts-config-api`'s D7 SPARQL
    /// update guard resolves which graphs are protected by calling this method; a strict join
    /// that dropped datadir-less instances from the result would silently disarm that guard for
    /// them, an empty list standing in for what should be an error.
    pub fn list_kg_instances(&self) -> Result<Vec<KgInstanceConfig>> {
        let sparql = format!(
            "SELECT ?label ?prefix ?datadir WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               ?inst a <{CORE_NS}KgInstance> ; \
                     <{CORE_NS}label> ?label ; \
                     <{CORE_NS}iriPrefix> ?prefix . \
               OPTIONAL {{ ?inst <{CORE_NS}datadir> ?datadir }} \
             }} }}"
        );
        self.store
            .select(&sparql)?
            .into_iter()
            .map(|row| {
                Ok(KgInstanceConfig {
                    label: col(&row, "label")
                        .ok_or_else(|| ConfigGraphError::InvalidIri("missing label".into()))?,
                    iri_prefix: col(&row, "prefix")
                        .ok_or_else(|| ConfigGraphError::InvalidIri("missing iriPrefix".into()))?,
                    datadir: col(&row, "datadir"),
                })
            })
            .collect()
    }

    /// Rename a registered KG instance: `new_label` resolves it from here on, while its
    /// assigned prefix -- and its datadir (contreforts-workspace#58 D8, part 1) -- stay
    /// byte-identical (contreforts-workspace#18 Q2 -- this is the entire reason the prefix is
    /// assigned independently of the label rather than derived from it; the same reasoning
    /// applies to the datadir, which is what `GraphStore::open_for_instance` actually opens --
    /// losing it on rename would silently orphan the instance's own on-disk store). Moves the
    /// record to a new subject IRI (`{DATA_NS}kg-instance/{new_label}`); the old label no longer
    /// resolves anything afterward. Fails if `old_label` is not registered, or if `new_label`
    /// already names a *different* instance.
    pub fn rename_kg_instance(&self, old_label: &str, new_label: &str) -> Result<()> {
        let existing = self.get_kg_instance(old_label)?.ok_or_else(|| {
            ConfigGraphError::InvalidIri(format!(
                "no KG instance registered under label '{old_label}'"
            ))
        })?;

        if old_label != new_label
            && let Some(collision) = self.get_kg_instance(new_label)?
        {
            return Err(ConfigGraphError::KgInstanceLabelConflict {
                label: new_label.to_string(),
                existing_prefix: collision.iri_prefix,
            });
        }

        let old_node = self.node(&kg_instance_iri(old_label))?;
        remove_subject_from_named_graph(self.store, &old_node, &self.graph)?;

        let new_node = self.node(&kg_instance_iri(new_label))?;
        self.write_type(&new_node, &format!("{CORE_NS}KgInstance"))?;
        self.write_literal(&new_node, &format!("{CORE_NS}label"), new_label, None)?;
        self.write_literal(
            &new_node,
            &format!("{CORE_NS}iriPrefix"),
            &existing.iri_prefix,
            None,
        )?;
        if let Some(datadir) = &existing.datadir {
            self.write_literal(&new_node, &format!("{CORE_NS}datadir"), datadir, None)?;
        }
        Ok(())
    }

    /// The label of the registered instance currently holding `prefix`, if any. Checked in
    /// Rust over [`Self::list_kg_instances`] rather than embedding `prefix` as a SPARQL string
    /// literal -- an assigned prefix is operator-supplied, and this sidesteps having to escape
    /// it for safe embedding in a query.
    fn label_using_prefix(&self, prefix: &str) -> Result<Option<String>> {
        Ok(self
            .list_kg_instances()?
            .into_iter()
            .find(|instance| instance.iri_prefix == prefix)
            .map(|instance| instance.label))
    }

    /// The label of the registered instance currently holding `datadir`, if any -- the
    /// datadir-uniqueness counterpart to [`Self::label_using_prefix`] (contreforts-workspace#58
    /// D8, part 1). Same reasoning: checked in Rust over [`Self::list_kg_instances`] rather than
    /// embedded as a SPARQL string literal, since a datadir is operator-supplied. Instances with
    /// `datadir: None` never match here -- an unset datadir claims nothing.
    fn label_using_datadir(&self, datadir: &str) -> Result<Option<String>> {
        Ok(self
            .list_kg_instances()?
            .into_iter()
            .find(|instance| instance.datadir.as_deref() == Some(datadir))
            .map(|instance| instance.label))
    }

    /// Delete a registered KG instance's *definition* record.
    ///
    /// D9 (contreforts-workspace#58; #18 Q4, "wipe is not delete"): a separate, explicit, rare
    /// operation from wiping the instance's *data* (`contreforts_kg::GraphStore::wipe`, routine,
    /// lives in `contreforts-kg` and never touches this store at all). Refuses, before removing
    /// anything, when:
    /// - `label` names no registered instance at all (a named error, never a silent `Ok(())`
    ///   indistinguishable from a real deletion -- see
    ///   [`ConfigGraphError::KgInstanceUnregisteredForDelete`]);
    /// - a `KnowledgeBaseConfig`, in any company, still names this instance via
    ///   `kg_instance_label` -- the one legitimate config -> instance reference (#18: "config may
    ///   name a KB in the KB's definition record and nowhere else"). Deleting the instance out
    ///   from under that KB would leave D5's own graph-prefix guard with nothing to check the
    ///   KB's graph against, so this is refused (see
    ///   [`ConfigGraphError::KgInstanceDeleteBlockedByKb`]).
    ///
    /// Protecting that one KB -> instance link transitively protects any connector or agent that
    /// in turn targets that KB (`Self::remove_knowledge_base`'s own guard), without this method
    /// needing to know anything about connectors or agents at all.
    ///
    /// Every check runs, and any refusal returns, before a single triple is removed -- a refused
    /// delete changes nothing, rather than rolling back a partial removal.
    pub fn remove_kg_instance(&self, label: &str) -> Result<()> {
        if self.get_kg_instance(label)?.is_none() {
            return Err(ConfigGraphError::kg_instance_unregistered_for_delete(label));
        }

        if let Some((company_slug, kb_label)) = self.find_kb_belonging_to_instance(label)? {
            return Err(ConfigGraphError::kg_instance_delete_blocked_by_kb(
                label,
                &kb_label,
                &company_slug,
            ));
        }

        let node = self.node(&kg_instance_iri(label))?;
        remove_subject_from_named_graph(self.store, &node, &self.graph)?;
        Ok(())
    }

    /// The `(company_slug, kb_label)` of a `KnowledgeBaseConfig`, across every registered
    /// company, whose `kg_instance_label` names `instance_label`, if any
    /// (contreforts-workspace#58 D9) -- the single record type that can reference a
    /// `KgInstanceConfig` by label, verified by grepping the whole workspace for
    /// `kg_instance_label`/`kgInstanceLabel` (see `tests/kg_instance_delete.rs`'s own module
    /// doc comment).
    fn find_kb_belonging_to_instance(
        &self,
        instance_label: &str,
    ) -> Result<Option<(String, String)>> {
        for company in self.list_companies()? {
            for kb in self.list_knowledge_bases(&company.slug)? {
                if kb.kg_instance_label.as_deref() == Some(instance_label) {
                    return Ok(Some((company.slug, kb.label)));
                }
            }
        }
        Ok(None)
    }

    // ── Imported ontologies (contreforts-workspace#18, new requirement 1) ────
    //
    // The third class of graph in this store (see `crate::IMPORTED_ONTOLOGY_GRAPH_PREFIX`'s
    // table). Operator-supplied vocabulary, durable, never rebuilt at startup. Two records per
    // import: a definition record in CONFIG_GRAPH (label, graph IRI, optional provenance) and the
    // ontology's own named graph. The definition record is what makes an import enumerable,
    // removable, and checkable at startup; a bare graph with no record would be invisible to every
    // one of those.

    /// Import (or re-import) an ontology under `label`, replacing whatever that label held before.
    /// Returns the record as stored, with `triple_count` read back from the store.
    ///
    /// Guard: the graph this mints must not fall under any registered `KgInstanceConfig`'s
    /// `iri_prefix` -- see [`ConfigGraphError::ImportedOntologyGraphCollidesWithInstance`].
    /// [`crate::ConfigStore::replace_named_graph`] separately refuses the reserved product graph
    /// and the config graph, so all three protected spaces are covered, each by the layer that
    /// owns it and each with its own named error.
    ///
    /// **Not guarded against here, deliberately: a registered KB's own `graph`.** Every other
    /// write path in this file calls `reject_kb_graph_reference`; this one does not,
    /// because the check is unreachable rather than merely unlikely -- a KB's graph must fall under
    /// its instance's registered prefix ([`Self::set_knowledge_base`]'s own guard), and an instance
    /// prefix broad enough to also cover [`IMPORTED_ONTOLOGY_GRAPH_PREFIX`] is already refused two
    /// lines below. Adding the call would produce a branch no test could ever exercise, which this
    /// repo treats as worse than no branch.
    ///
    /// **Order of operations: graph first, record second.** If the process dies between them, the
    /// graph holds data no record names -- which [`Self::validate_startup`] cannot see, but which
    /// re-importing the same label repairs completely (the replace clears it first). The reverse
    /// order would leave a record naming a graph that was never written, i.e. a
    /// reported-as-healthy import of nothing.
    pub fn import_ontology(
        &self,
        label: &str,
        source_uri: Option<&str>,
        format: OntologyFormat,
        data: &[u8],
    ) -> Result<ImportedOntologyConfig> {
        let graph_iri = imported_ontology_graph_iri(label);
        self.reject_ontology_graph_collision(label, &graph_iri)?;

        let graph_node = self.node(&graph_iri)?;
        let triple_count =
            self.store
                .replace_named_graph(&graph_node, format.rdf_format(), data)?;

        let record = ImportedOntologyConfig {
            label: label.to_string(),
            graph: graph_iri,
            source_uri: source_uri.map(str::to_string),
            triple_count,
        };
        self.write_imported_ontology_record(&record)?;
        Ok(record)
    }

    /// Fetch one imported ontology's record by label, or `None` if never imported.
    ///
    /// `sourceUri` is read with `OPTIONAL`, the same way [`KgInstanceConfig::datadir`] is and for
    /// the same reason: a strict join on an optional field silently hides whole records, and a
    /// hidden record is one [`Self::validate_startup`] never examines.
    pub fn get_imported_ontology(&self, label: &str) -> Result<Option<ImportedOntologyConfig>> {
        let iri = imported_ontology_iri(label);
        let sparql = format!(
            "SELECT ?graph ?source WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               <{iri}> a <{CORE_NS}ImportedOntology> ; <{CORE_NS}graphIri> ?graph . \
               OPTIONAL {{ <{iri}> <{CORE_NS}sourceUri> ?source }} \
             }} }}"
        );
        let rows = self.store.select(&sparql)?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let graph = col(row, "graph")
            .ok_or_else(|| ConfigGraphError::InvalidIri("missing graphIri".into()))?;
        let triple_count = self.store.named_graph_len(&self.node(&graph)?)?;
        Ok(Some(ImportedOntologyConfig {
            label: label.to_string(),
            graph,
            source_uri: col(row, "source"),
            triple_count,
        }))
    }

    /// Every imported ontology, each with its live triple count.
    pub fn list_imported_ontologies(&self) -> Result<Vec<ImportedOntologyConfig>> {
        let sparql = format!(
            "SELECT ?label ?graph ?source WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               ?ont a <{CORE_NS}ImportedOntology> ; \
                    <{CORE_NS}label> ?label ; \
                    <{CORE_NS}graphIri> ?graph . \
               OPTIONAL {{ ?ont <{CORE_NS}sourceUri> ?source }} \
             }} }}"
        );
        self.store
            .select(&sparql)?
            .into_iter()
            .map(|row| {
                let graph = col(&row, "graph")
                    .ok_or_else(|| ConfigGraphError::InvalidIri("missing graphIri".into()))?;
                let triple_count = self.store.named_graph_len(&self.node(&graph)?)?;
                Ok(ImportedOntologyConfig {
                    label: col(&row, "label")
                        .ok_or_else(|| ConfigGraphError::InvalidIri("missing label".into()))?,
                    graph,
                    source_uri: col(&row, "source"),
                    triple_count,
                })
            })
            .collect()
    }

    /// Remove an imported ontology: its graph *and* its definition record. Returns how many
    /// triples were dropped.
    ///
    /// An unknown label is [`ConfigGraphError::ImportedOntologyUnregistered`], never a silent
    /// `Ok(())` -- #18 Q4's "wipe is not delete" reasoning restated for this record type: the
    /// caller must be able to tell "there was nothing there" from "it is gone now".
    ///
    /// **Graph first, record second**, the recoverable ordering: a failure between the two leaves
    /// a record naming an empty graph, which [`Self::validate_startup`] reports and which a second
    /// call to this method finishes cleaning up. The reverse would leave an orphan graph with no
    /// record -- invisible to every listing and unreachable by any delete.
    ///
    /// Unlike [`Self::remove_kg_instance`] and [`Self::remove_knowledge_base`], this takes no
    /// referential guard, and that is a statement rather than an omission: nothing in the config
    /// graph references an imported ontology **today**. When per-instance term alignment lands
    /// (contreforts-workspace#81, #18's new requirement 2), a mapping record will reference an
    /// imported concept, and this method must grow a blocked-by-mapping refusal in that same
    /// change -- the pattern [`Self::remove_knowledge_base`] already establishes.
    pub fn remove_imported_ontology(&self, label: &str) -> Result<usize> {
        let Some(record) = self.get_imported_ontology(label)? else {
            return Err(ConfigGraphError::imported_ontology_unregistered(label));
        };

        let graph_node = self.node(&record.graph)?;
        let removed = self.store.clear_named_graph(&graph_node)?;

        let record_node = self.node(&imported_ontology_iri(label))?;
        remove_subject_from_named_graph(self.store, &record_node, &self.graph)?;
        Ok(removed)
    }

    /// Refuse an ontology graph that falls inside a registered KG instance's IRI space. The
    /// write-time half of [`Self::validate_startup`]'s invariant 3b; see
    /// [`ConfigGraphError::ImportedOntologyGraphCollidesWithInstance`] for why the direction
    /// matters.
    fn reject_ontology_graph_collision(&self, label: &str, graph_iri: &str) -> Result<()> {
        for instance in self.list_kg_instances()? {
            if graph_iri.starts_with(&instance.iri_prefix) {
                return Err(
                    ConfigGraphError::imported_ontology_graph_collides_with_instance(
                        label,
                        graph_iri,
                        &instance.label,
                        &instance.iri_prefix,
                    ),
                );
            }
        }
        Ok(())
    }

    /// Write (replacing) one imported ontology's definition record. `triple_count` is **not**
    /// written -- see [`ImportedOntologyConfig`]'s doc comment.
    fn write_imported_ontology_record(&self, record: &ImportedOntologyConfig) -> Result<()> {
        let node = self.node(&imported_ontology_iri(&record.label))?;
        remove_subject_from_named_graph(self.store, &node, &self.graph)?;
        self.write_type(&node, &format!("{CORE_NS}ImportedOntology"))?;
        self.write_literal(&node, &format!("{CORE_NS}label"), &record.label, None)?;
        self.write_literal(&node, &format!("{CORE_NS}graphIri"), &record.graph, None)?;
        if let Some(uri) = &record.source_uri {
            self.write_literal(&node, &format!("{CORE_NS}sourceUri"), uri, None)?;
        }
        Ok(())
    }

    // ── KB-reference guard (contreforts-workspace#58 D5, second invariant) ───
    //
    // #18 Q3 / comment 7969: "exactly one config record may name a KB graph IRI -- the KB's own
    // `KnowledgeBaseConfig.graph` -- and no other config record may name one at all." Every
    // registered KB's own graph is the one value nothing *else* may ever store verbatim.
    // `all_registered_kb_graphs` is the single query every write-time caller (`write_connector`,
    // `set_connector_target_kb`, `set_agent`) and `validate_startup` use to know what "a
    // registered KB's own graph IRI" currently means -- global across every company, since a
    // connector or agent in one company could just as easily be handed another company's KB
    // graph IRI.

    /// Every currently-registered KB's own `graph`, across every company -- the value set D5's
    /// second invariant reserves to `KnowledgeBaseConfig.graph` alone.
    fn all_registered_kb_graphs(&self) -> Result<Vec<String>> {
        let sparql = format!(
            "SELECT ?graph WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               ?kb a <{CORE_NS}KnowledgeBase> ; <{CORE_NS}graphIri> ?graph \
             }} }}"
        );
        self.store
            .select(&sparql)?
            .into_iter()
            .map(|row| {
                col(&row, "graph")
                    .ok_or_else(|| ConfigGraphError::InvalidIri("missing graphIri".into()))
            })
            .collect()
    }

    /// Reject any of `values` that equals a currently-registered KB's own `graph`, naming the
    /// offending value. Used at every write-time call site of D5's second invariant; see the
    /// section doc comment above.
    fn reject_kb_graph_reference<'v>(
        &self,
        values: impl IntoIterator<Item = &'v str>,
    ) -> Result<()> {
        let kb_graphs = self.all_registered_kb_graphs()?;
        if kb_graphs.is_empty() {
            return Ok(());
        }
        for value in values {
            if kb_graphs.iter().any(|g| g == value) {
                return Err(ConfigGraphError::kb_graph_referenced_elsewhere(value));
            }
        }
        Ok(())
    }

    // ── Target-KB link (contreforts-workspace#58 D4) ─────────────────────────
    //
    // A connector's config names the knowledge base it feeds, one-directionally -- a connector
    // names its target KB, a KB never names its connectors (contreforts-workspace#18 point 3).
    // Stored as a **literal** label on the connector's own subject, not an IRI reference to the
    // KB's node: contreforts-workspace#58 ruling 3 keeps this deliberately ambiguity-proof.
    // #18's own text is unclear on which direction "config gains a Target-KB link" describes --
    // the prose reads config -> KB, but the direction rule is written "KB graph -> config
    // graph, never the reverse". A literal label satisfies both readings at once, because it
    // creates *no RDF edge* across graphs in either direction: this predicate's object is a
    // plain string that happens to match a `KnowledgeBaseConfig::label`, not a `NamedNode`
    // pointing into KB data. D5 must settle this ambiguity definitively when it builds the
    // write-time/startup guard -- a guard cannot enforce a direction the design has not fixed.

    /// Set (or replace) the label of the knowledge base a connector targets. Does not validate
    /// that `kb_label` names a KB that actually exists -- contreforts-workspace#58 D5's guard is
    /// what enforces referential validity; D4 only establishes the link itself.
    pub fn set_connector_target_kb(
        &self,
        company_slug: &str,
        connector_kind: &str,
        label: Option<&str>,
        kb_label: &str,
    ) -> Result<()> {
        self.reject_kb_graph_reference(std::iter::once(kb_label))?;

        let conn_iri = namespaces::connector_iri(connector_kind, company_slug, label);
        let conn_node = self.node(&conn_iri)?;
        let pred_iri = format!("{CORE_NS}targetKnowledgeBase");
        let pred_node = self.node(&pred_iri)?;

        // Idempotent: drop any previously-set target before writing the new one, so re-linking
        // a connector replaces rather than accumulates a second literal.
        let quads: Vec<_> = self
            .store
            .inner()
            .quads_for_pattern(
                Some((&conn_node).into()),
                Some((&pred_node).into()),
                None,
                Some((&self.graph).into()),
            )
            .collect::<std::result::Result<_, _>>()?;
        for quad in quads {
            self.store.inner().remove(&quad)?;
        }

        self.write_literal(&conn_node, &pred_iri, kb_label, None)
    }

    /// The label of the knowledge base a connector targets, or `None` if never linked.
    pub fn get_connector_target_kb(
        &self,
        company_slug: &str,
        connector_kind: &str,
        label: Option<&str>,
    ) -> Result<Option<String>> {
        let conn_iri = namespaces::connector_iri(connector_kind, company_slug, label);
        let sparql = format!(
            "SELECT ?kb WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               <{conn_iri}> <{CORE_NS}targetKnowledgeBase> ?kb \
             }} }}"
        );
        let rows = self.store.select(&sparql)?;
        Ok(rows.first().and_then(|row| col(row, "kb")))
    }

    // ── Startup validation (contreforts-workspace#58 D5) ─────────────────────
    //
    // A write-time-only guard is bypassable through the unrestricted raw SPARQL `update` route
    // (`contreforts-config-api/src/routes/graph.rs`, D7): anything written directly through
    // `ConfigStore::inner()` never passes through `set_knowledge_base`, `write_connector` or
    // `set_connector_target_kb` at all. `validate_startup` re-checks both of D5's invariants
    // directly against the store's actual contents, so a corruption that arrived any other way
    // is still caught -- later than write time, but not never.

    /// Re-check both of D5's invariants -- and, since contreforts-workspace#18's new requirement
    /// 1, invariant 3 on imported ontologies, and since contreforts/contreforts-kg#10, invariant
    /// 4 on text-mirror connectors -- against the store's actual contents, independent
    /// of whichever write path (if any) put them there. Returns every violation found, each naming
    /// the offending record, the offending value, and the rule violated -- not merely the first
    /// one, so a single corrupted store surfaces its whole problem at once rather than one
    /// restart at a time.
    ///
    /// Invariants 1-3 exist because a write-time guard is bypassable; invariant 4 is different in
    /// kind -- nothing bypasses anything, the state it refuses is reachable through the ordinary
    /// create-then-link provisioning path by simply not performing the second step. See its own
    /// comment below for why it lives here rather than in `set_text_mirror_connector`.
    ///
    /// Meant to be called once at process startup, alongside [`crate::ConfigStore::reload_product_graph`]
    /// (D6's own startup pass) -- see that method's doc comment for why a startup pass is what
    /// makes an invariant real rather than merely convenient to check at the one write path that
    /// happens to exist today.
    pub fn validate_startup(&self) -> std::result::Result<(), Vec<String>> {
        let mut violations = Vec::new();

        let instances = self
            .list_kg_instances()
            .map_err(|e| vec![format!("failed to list KG instances: {e}")])?;
        let companies = self
            .list_companies()
            .map_err(|e| vec![format!("failed to list companies: {e}")])?;

        // Invariant 1 (contreforts-workspace#58 D5, kb_graph_prefix_guard.rs): a KB's own graph
        // must fall under its claimed instance's registered prefix. Checked directly off
        // `list_knowledge_bases`' raw read -- which performs no validation of its own -- rather
        // than through `set_knowledge_base`, so a KB corrupted via `ConfigStore::inner()` (never
        // touching that guarded write path) is still examined here.
        for company in &companies {
            let kbs = match self.list_knowledge_bases(&company.slug) {
                Ok(kbs) => kbs,
                Err(e) => {
                    violations.push(format!(
                        "failed to list knowledge bases for company '{}': {e}",
                        company.slug
                    ));
                    continue;
                }
            };
            for kb in kbs {
                let Some(graph) = &kb.graph else {
                    continue;
                };
                let Some(instance_label) = &kb.kg_instance_label else {
                    // D8 part 2c (contreforts-workspace#58, comment 8127, "carried forward
                    // rather than fixed"): this skip is now re-derived from the store's
                    // *current* instance count, the same way `resolve_kg_instance_label` does
                    // at write time -- not an unconditional per-KB exemption.
                    //
                    // The asymmetry to preserve, not collapse: at *write* time, `None` with
                    // zero instances registered stays accepted (`tests/kb_instance_link.rs`'s
                    // `a_kb_with_no_instance_named_and_no_instance_registered_is_accepted_with_no_association`)
                    // -- vacuously fine, there was nothing else for the KB to point into. A KB
                    // written while zero instances existed keeps `kg_instance_label: None`
                    // forever unless it is written again, so that same reasoning still holds
                    // here *while the store still has zero instances*: nothing to check this
                    // graph against, stay exempt.
                    //
                    // But once at least one instance is registered -- even one registered
                    // *after* this KB was written, with the KB never re-saved -- "another
                    // instance's data" becomes a real, checkable concept for this KB too, and
                    // silently exempting it forever is exactly the "unchecked reported as fine"
                    // shape this epic's guards exist to close (the same shape `set_agent`'s own
                    // missed-scope fix above closed for `Agent`). This KB's own instance
                    // affiliation is unknown -- there is no claimed instance to check the graph
                    // against, only the fact that one now could exist -- so this is reported as
                    // its own violation rather than silently passed or guessed at.
                    if instances.is_empty() {
                        continue;
                    }
                    violations.push(format!(
                        "knowledge base '{}' (company '{}') has graph '{graph}' but names no \
                         KG instance, and {} KG instance(s) are now registered -- once at \
                         least one instance exists, an unassociated graph can no longer be \
                         verified against anything; re-save this knowledge base naming its KG \
                         instance explicitly via `kg_instance_label`",
                        kb.label,
                        company.slug,
                        instances.len()
                    ));
                    continue;
                };
                match instances.iter().find(|i| &i.label == instance_label) {
                    Some(instance) => {
                        if !graph.starts_with(&instance.iri_prefix) {
                            violations.push(format!(
                                "knowledge base '{}' (company '{}') claims KG instance '{}', \
                                 but its graph '{graph}' does not fall under that instance's \
                                 registered prefix '{}'",
                                kb.label, company.slug, instance_label, instance.iri_prefix
                            ));
                        }
                    }
                    None => violations.push(format!(
                        "knowledge base '{}' (company '{}') names KG instance '{instance_label}', \
                         which is not registered",
                        kb.label, company.slug
                    )),
                }
            }
        }

        // Invariant 2 (contreforts-workspace#58 D5, kb_reference_guard.rs /
        // tests/startup_validation.rs's Target-KB corruption case): no config record but a KB's
        // own `KnowledgeBaseConfig.graph` may store a registered KB's graph IRI verbatim. Scanned
        // directly: every literal object on every connector-typed subject (`ALL_CONNECTOR_DESCRIPTORS`
        // is the same one list `write_connector` and `remove_connector` already use, so this
        // cannot silently diverge from what the write-time guard covers), across every declared
        // or undeclared namespace resolution -- catching a Target-KB link or any other connector
        // field corrupted directly via `ConfigStore::inner()`. Also scans `core:Agent` --
        // `set_agent`'s `knowledge_base_label` names a KB exactly the way the Target-KB link
        // does, and `Agent` is not a connector kind, so it is not in `ALL_CONNECTOR_DESCRIPTORS`
        // and was missed by this scan (and by `set_agent`'s own write-time guard) until this
        // review found it: a `usesKnowledgeBase` literal set to a registered KB's own graph IRI
        // was accepted at write time and invisible here, the exact "unchecked reported as fine"
        // shape this epic's guards exist to close.
        let kb_graphs = match self.all_registered_kb_graphs() {
            Ok(graphs) => graphs,
            Err(e) => {
                violations.push(format!("failed to list registered KB graphs: {e}"));
                Vec::new()
            }
        };
        if !kb_graphs.is_empty() {
            let connector_type_iris = connector_descriptors()
                .into_iter()
                .map(|d| (d.kind, self.connector_namespace(d).class_iri(d)));
            let agent_type_iri = std::iter::once(("agent", format!("{CORE_NS}Agent")));
            for (kind, type_iri) in connector_type_iris.chain(agent_type_iri) {
                let sparql = format!(
                    "SELECT ?s ?p ?o WHERE {{ \
                     GRAPH <{CONFIG_GRAPH}> {{ \
                       ?s a <{type_iri}> ; ?p ?o . \
                       FILTER(isLiteral(?o)) \
                     }} }}"
                );
                let rows = match self.store.select(&sparql) {
                    Ok(rows) => rows,
                    Err(e) => {
                        violations.push(format!(
                            "failed to scan '{kind}' for D5's second invariant: {e}"
                        ));
                        continue;
                    }
                };
                for row in rows {
                    let Some(o) = col(&row, "o") else { continue };
                    if kb_graphs.iter().any(|g| g == &o) {
                        let s = col(&row, "s").unwrap_or_default();
                        let p = col(&row, "p").unwrap_or_default();
                        violations.push(format!(
                            "'{s}' stores '{o}' on predicate <{p}> -- that value is a \
                             registered knowledge base's own graph IRI, which only that KB's own \
                             `KnowledgeBaseConfig.graph` may hold"
                        ));
                    }
                }
            }
        }

        // Invariant 3 (contreforts-workspace#18, new requirement 1): every imported ontology must
        // (a) live under the prefix reserved for imports, (b) not fall inside a registered KG
        // instance's IRI space, and (c) actually hold triples.
        //
        // (b) is the half no write-time guard can cover on its own: `import_ontology` checks the
        // instances registered *at import time*, and an instance registered afterwards with a
        // broad prefix swallows an ontology that was legitimate when it landed. Same shape as
        // invariant 1's "instances registered after the KB was written" case above, and the reason
        // #18 Q3 answered "write-time *and* startup" rather than either alone.
        //
        // (c) is what turns the record/graph pair's non-atomicity into a reported condition rather
        // than a silent one: a record naming an empty graph is a phantom import -- listed in the
        // UI, aligned against by nothing, reporting a vocabulary that is not there. Also the one
        // thing that catches an ontology graph emptied through the raw SPARQL update route, which
        // is deliberately still allowed to write these graphs (they are configuration, not
        // reserved data), and which therefore cannot be relied on to leave them intact.
        match self.list_imported_ontologies() {
            Err(e) => violations.push(format!("failed to list imported ontologies: {e}")),
            Ok(ontologies) => {
                for ontology in ontologies {
                    if !ontology.graph.starts_with(IMPORTED_ONTOLOGY_GRAPH_PREFIX) {
                        violations.push(format!(
                            "imported ontology '{}' names graph '{}', which is not under the \
                             reserved imported-ontology prefix '{}' -- an import's graph is \
                             minted, not chosen, so this record was not written by \
                             `import_ontology`",
                            ontology.label, ontology.graph, IMPORTED_ONTOLOGY_GRAPH_PREFIX
                        ));
                    }
                    if let Some(instance) = instances
                        .iter()
                        .find(|i| ontology.graph.starts_with(&i.iri_prefix))
                    {
                        violations.push(format!(
                            "imported ontology '{}' lives in graph '{}', which falls under \
                             registered KG instance '{}' (IRI prefix '{}') -- a re-sync of that \
                             instance would destroy an operator-supplied vocabulary",
                            ontology.label, ontology.graph, instance.label, instance.iri_prefix
                        ));
                    }
                    if ontology.triple_count == 0 {
                        violations.push(format!(
                            "imported ontology '{}' is registered against graph '{}', but that \
                             graph holds no triples -- the import is recorded and absent",
                            ontology.label, ontology.graph
                        ));
                    }
                }
            }
        }

        // Invariant 4 (contreforts/contreforts-kg#10, decision recorded 2026-08-11): every
        // text-mirror connector must name the knowledge base whose corpus it mirrors. A mirror is
        // the same documents as a vector store in another form -- `kb_grep` over a flat text tree
        // -- and it carries no ACL field of its own, deliberately (see
        // `TextMirrorConnectorConfig`): its perimeter *is* the knowledge base it is linked to. A
        // mirror linked to nothing is therefore a lexical view of a corpus with none of the
        // boundary the ANN view of the same corpus has.
        //
        // Conditional on the connector existing, deliberately: a deployment holding no text-mirror
        // connector at all is complete, not incomplete. The rule is "if you have one, it is
        // bound", never "you must have one" -- getting that wrong would refuse to start every
        // deployment that does not use `kb_grep`.
        //
        // #10 weighed three placements before choosing this one:
        //   * Require the link in `set_text_mirror_connector`. Rejected: it would force the KB to
        //     be named before the connector exists, inverting the create-then-link order the link
        //     is built around -- `set_connector_target_kb` is a separate call by construction, and
        //     `write_connector` above goes out of its way to preserve `targetKnowledgeBase` across
        //     a re-save precisely because the two writes are independent. contreforts is a
        //     framework a third party builds their own ERP on; this would restructure their
        //     provisioning flow to satisfy an invariant they did not choose.
        //   * Leave it optional and report an unbound mirror as a state, the way an absent
        //     `admin_url` is reported as "not provisionable". Rejected: it lets a deployment run
        //     mis-configured indefinitely, and an operator who did not write the configuration has
        //     no reason to consult a field they do not know exists.
        //   * Here, where D5's cross-connector invariants already live and already walk every
        //     descriptor: the misconfiguration fails at startup, loudly, naming the connector --
        //     the kindest failure available to someone operating a deployment they did not write.
        //
        // What this deliberately does *not* check: whether a mirror's KB and the vector store's KB
        // agree. #10 was filed for exactly that hazard, and it turned out to be structurally
        // inexpressible -- a mirror names a knowledge base, and a `KnowledgeBaseConfig` names
        // exactly one `vector_store_label`, so given the mirror's KB the store is determined and
        // there is no second place for the two to disagree. Dangling and duplicate references are
        // not checked here either, for the opposite reason: `find_connector_targeting_kb` walks
        // `ALL_CONNECTOR_DESCRIPTORS`, which contains `TEXT_MIRROR`, so text-mirror is already
        // inside D5's existing guards for those. The gap this closes is only "no reference at
        // all", which is the one reachable bad state left.
        for company in &companies {
            let labels = match self.list_connector_labels(&company.slug, &TEXT_MIRROR) {
                Ok(labels) => labels,
                Err(e) => {
                    violations.push(format!(
                        "failed to list text-mirror connectors for company '{}': {e}",
                        company.slug
                    ));
                    continue;
                }
            };
            for label in labels {
                let target = match self.get_connector_target_kb(
                    &company.slug,
                    TEXT_MIRROR.kind,
                    Some(&label),
                ) {
                    Ok(target) => target,
                    Err(e) => {
                        violations.push(format!(
                            "failed to read the target knowledge base of text-mirror connector \
                             '{label}' (company '{}'): {e}",
                            company.slug
                        ));
                        continue;
                    }
                };
                // A blank label counts as unbound rather than as a dangling reference. It names
                // no knowledge base any more than `None` does, and the raw SPARQL update route
                // invariants 1-3 exist for can write one; treating it as "bound" here would make
                // an empty string the one way past this guard.
                let bound = target.as_deref().is_some_and(|kb| !kb.trim().is_empty());
                if !bound {
                    violations.push(format!(
                        "text-mirror connector '{label}' (company '{}') names no knowledge base \
                         -- a text mirror is one knowledge base's corpus in lexical form and has \
                         no access boundary of its own, so an unbound mirror exposes documents to \
                         `kb_grep` that the knowledge base's own perimeter would restrict. Link it \
                         to the knowledge base whose corpus it mirrors, then start again: \
                         `set_connector_target_kb(\"{}\", \"{}\", Some(\"{label}\"), \
                         \"<knowledge base label>\")` -- the same `core:targetKnowledgeBase` link \
                         every other connector kind carries. The connector is written and linked \
                         in two separate steps, so a mirror created but never linked reaches this \
                         state through the ordinary provisioning path. If the mirror is not in \
                         use, delete the connector instead",
                        company.slug, company.slug, TEXT_MIRROR.kind
                    ));
                }
            }
        }

        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations)
        }
    }

    // ── Agent CRUD ────────────────────────────────────────────────────────────

    /// Upsert an Agent for a company.
    ///
    /// Enforces D5's second invariant (contreforts-workspace#58, comment 7969; #18 Q3) on
    /// `config.knowledge_base_label`, the same as `write_connector`'s generic engine and
    /// `set_connector_target_kb` already do for their own KB-naming fields -- an `AgentConfig` is
    /// exactly as much "a config record other than the KB's own definition" as a connector's
    /// Target-KB link is, and was missed when D5 landed: `ALL_CONNECTOR_DESCRIPTORS`-driven
    /// enforcement never considered `Agent`, which is not a connector kind at all. Without this,
    /// an agent's `knowledge_base_label` could be set to a registered KB's own `graph` IRI
    /// verbatim -- the exact violation `tests/kb_reference_guard.rs` proves is rejected for the
    /// Target-KB link -- through this equally legitimate, pre-existing entry point instead.
    pub fn set_agent(&self, company_slug: &str, config: &AgentConfig) -> Result<()> {
        self.require_company(company_slug)?;
        self.reject_kb_graph_reference(std::iter::once(config.knowledge_base_label.as_str()))?;

        let agent_iri = namespaces::agent_iri(company_slug, &config.label);
        let agent_node = self.node(&agent_iri)?;
        let company_node = self.node(&namespaces::company_iri(company_slug))?;

        remove_subject_from_named_graph(self.store, &agent_node, &self.graph)?;

        self.write_type(&agent_node, &format!("{CORE_NS}Agent"))?;
        self.write_literal(&agent_node, &format!("{CORE_NS}label"), &config.label, None)?;
        if let Some(name) = &config.display_name {
            self.write_literal(&agent_node, &format!("{CORE_NS}displayName"), name, None)?;
        }
        self.write_literal(
            &agent_node,
            &format!("{CORE_NS}usesKnowledgeBase"),
            &config.knowledge_base_label,
            None,
        )?;
        for channel in &config.channels {
            let value = format!("{}:{}", channel.kind, channel.label);
            self.write_literal(&agent_node, &format!("{CORE_NS}usesChannel"), &value, None)?;
        }

        self.write_triple(
            &company_node,
            &format!("{CORE_NS}hasAgent"),
            Term::NamedNode(agent_node),
        )
    }

    /// Fetch a specific Agent by label.
    pub fn get_agent(&self, company_slug: &str, label: &str) -> Result<Option<AgentConfig>> {
        let agent_iri = namespaces::agent_iri(company_slug, label);
        let sparql = format!(
            "SELECT ?displayName ?kbLabel ?channel WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               <{agent_iri}> a <{CORE_NS}Agent> ; \
                             <{CORE_NS}usesKnowledgeBase> ?kbLabel . \
               OPTIONAL {{ <{agent_iri}> <{CORE_NS}displayName> ?displayName }} \
               OPTIONAL {{ <{agent_iri}> <{CORE_NS}usesChannel> ?channel }} \
             }} }}"
        );
        let rows = self.store.select(&sparql)?;
        if rows.is_empty() {
            return Ok(None);
        }
        let display_name = col(&rows[0], "displayName");
        let kb_label = col(&rows[0], "kbLabel").unwrap_or_default();
        let mut channels = Vec::new();
        for row in &rows {
            if let Some(value) = col(row, "channel")
                && let Some(ch) = parse_channel_ref(&value)
                && !channels.contains(&ch)
            {
                channels.push(ch);
            }
        }
        Ok(Some(AgentConfig {
            label: label.to_string(),
            display_name,
            knowledge_base_label: kb_label,
            channels,
        }))
    }

    /// List all Agents for a company.
    pub fn list_agents(&self, company_slug: &str) -> Result<Vec<AgentConfig>> {
        let company_iri = namespaces::company_iri(company_slug);
        let sparql = format!(
            "SELECT ?label ?displayName ?kbLabel ?channel WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               <{company_iri}> <{CORE_NS}hasAgent> ?agent . \
               ?agent a <{CORE_NS}Agent> ; \
                      <{CORE_NS}label> ?label ; \
                      <{CORE_NS}usesKnowledgeBase> ?kbLabel . \
               OPTIONAL {{ ?agent <{CORE_NS}displayName> ?displayName }} \
               OPTIONAL {{ ?agent <{CORE_NS}usesChannel> ?channel }} \
             }} }}"
        );
        let rows = self.store.select(&sparql)?;
        let mut by_label: std::collections::BTreeMap<String, AgentConfig> =
            std::collections::BTreeMap::new();
        for row in rows {
            let label = col(&row, "label").unwrap_or_default();
            let entry = by_label
                .entry(label.clone())
                .or_insert_with(|| AgentConfig {
                    label,
                    display_name: col(&row, "displayName"),
                    knowledge_base_label: col(&row, "kbLabel").unwrap_or_default(),
                    channels: Vec::new(),
                });
            if let Some(value) = col(&row, "channel")
                && let Some(ch) = parse_channel_ref(&value)
                && !entry.channels.contains(&ch)
            {
                entry.channels.push(ch);
            }
        }
        Ok(by_label.into_values().collect())
    }

    /// Remove an Agent and the company's link to it.
    pub fn remove_agent(&self, company_slug: &str, label: &str) -> Result<()> {
        let agent_iri = namespaces::agent_iri(company_slug, label);
        let agent_node = self.node(&agent_iri)?;
        let company_node = self.node(&namespaces::company_iri(company_slug))?;
        let has_agent_pred = self.node(&format!("{CORE_NS}hasAgent"))?;

        remove_subject_from_named_graph(self.store, &agent_node, &self.graph)?;
        self.store.remove_quad(
            &company_node,
            &has_agent_pred,
            &Term::NamedNode(agent_node),
            &self.graph,
        )?;
        Ok(())
    }

    // ── SPARQL Template CRUD ──────────────────────────────────────────────────

    /// Upsert a SPARQL template for a company.
    pub fn set_sparql_template(
        &self,
        company_slug: &str,
        config: &SparqlTemplateConfig,
    ) -> Result<()> {
        self.require_company(company_slug)?;

        let template_iri = namespaces::sparql_template_iri(company_slug, &config.label);
        let template_node = self.node(&template_iri)?;
        let company_node = self.node(&namespaces::company_iri(company_slug))?;

        remove_subject_from_named_graph(self.store, &template_node, &self.graph)?;

        self.write_type(&template_node, &format!("{CORE_NS}SparqlTemplate"))?;
        self.write_literal(
            &template_node,
            &format!("{CORE_NS}label"),
            &config.label,
            None,
        )?;
        self.write_literal(
            &template_node,
            &format!("{CORE_NS}description"),
            &config.description,
            None,
        )?;
        self.write_literal(
            &template_node,
            &format!("{CORE_NS}pattern"),
            &config.pattern,
            None,
        )?;

        self.write_triple(
            &company_node,
            &format!("{CORE_NS}hasSparqlTemplate"),
            Term::NamedNode(template_node),
        )
    }

    /// Fetch a specific SPARQL template by label.
    pub fn get_sparql_template(
        &self,
        company_slug: &str,
        label: &str,
    ) -> Result<Option<SparqlTemplateConfig>> {
        let template_iri = namespaces::sparql_template_iri(company_slug, label);
        let sparql = format!(
            "SELECT ?description ?pattern WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               <{template_iri}> a <{CORE_NS}SparqlTemplate> ; \
                                <{CORE_NS}description> ?description ; \
                                <{CORE_NS}pattern> ?pattern \
             }} }}"
        );
        let rows = self.store.select(&sparql)?;
        match rows.first() {
            None => Ok(None),
            Some(row) => Ok(Some(SparqlTemplateConfig {
                label: label.to_string(),
                description: col(row, "description").unwrap_or_default(),
                pattern: col(row, "pattern").unwrap_or_default(),
            })),
        }
    }

    /// List all SPARQL templates for a company.
    pub fn list_sparql_templates(&self, company_slug: &str) -> Result<Vec<SparqlTemplateConfig>> {
        let company_iri = namespaces::company_iri(company_slug);
        let sparql = format!(
            "SELECT ?label ?description ?pattern WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               <{company_iri}> <{CORE_NS}hasSparqlTemplate> ?t . \
               ?t a <{CORE_NS}SparqlTemplate> ; \
                  <{CORE_NS}label> ?label ; \
                  <{CORE_NS}description> ?description ; \
                  <{CORE_NS}pattern> ?pattern \
             }} }}"
        );
        self.store
            .select(&sparql)?
            .into_iter()
            .map(|row| {
                Ok(SparqlTemplateConfig {
                    label: col(&row, "label").unwrap_or_default(),
                    description: col(&row, "description").unwrap_or_default(),
                    pattern: col(&row, "pattern").unwrap_or_default(),
                })
            })
            .collect()
    }

    /// Remove a SPARQL template and the company's link to it.
    pub fn remove_sparql_template(&self, company_slug: &str, label: &str) -> Result<()> {
        let template_iri = namespaces::sparql_template_iri(company_slug, label);
        let template_node = self.node(&template_iri)?;
        let company_node = self.node(&namespaces::company_iri(company_slug))?;
        let has_template_pred = self.node(&format!("{CORE_NS}hasSparqlTemplate"))?;

        remove_subject_from_named_graph(self.store, &template_node, &self.graph)?;
        self.store.remove_quad(
            &company_node,
            &has_template_pred,
            &Term::NamedNode(template_node),
            &self.graph,
        )?;
        Ok(())
    }

    /// Ensure default SPARQL templates are present for a company.
    pub fn ensure_default_templates(&self, company_slug: &str) -> Result<()> {
        let defaults = vec![
            SparqlTemplateConfig {
                label: "find_by_type".into(),
                description: "Find entities of a specific RDF type (e.g., cforts:Invoice).".into(),
                pattern: "SELECT ?s WHERE { ?s a <{{type}}> } LIMIT {{limit}}".into(),
            },
            SparqlTemplateConfig {
                label: "filter_by_property".into(),
                description: "Find entities with a specific property value.".into(),
                pattern: "SELECT ?s WHERE { ?s <{{property}}> {{value}} } LIMIT {{limit}}".into(),
            },
            SparqlTemplateConfig {
                label: "related_entities".into(),
                description: "Find entities related to a specific entity via any predicate.".into(),
                pattern: "SELECT ?p ?o WHERE { <{{iri}}> ?p ?o } LIMIT {{limit}}".into(),
            },
        ];

        for template in defaults {
            if self
                .get_sparql_template(company_slug, &template.label)?
                .is_none()
            {
                self.set_sparql_template(company_slug, &template)?;
            }
        }
        Ok(())
    }

    /// Return all connectors registered for a company.
    pub fn list_connectors(&self, company_slug: &str) -> Result<Vec<ConnectorConfig>> {
        let mut out = Vec::new();
        for c in self.list_erpnext_connectors(company_slug)? {
            out.push(ConnectorConfig::ErpNext(c));
        }
        if let Some(c) = self.get_pennylane_connector(company_slug)? {
            out.push(ConnectorConfig::Pennylane(c));
        }
        for c in self.list_forgejo_connectors(company_slug)? {
            out.push(ConnectorConfig::Forgejo(c));
        }
        for c in self.list_gitlab_connectors(company_slug)? {
            out.push(ConnectorConfig::Gitlab(c));
        }
        for c in self.list_o365_connectors(company_slug)? {
            out.push(ConnectorConfig::O365(c));
        }
        for c in self.list_caldav_connectors(company_slug)? {
            out.push(ConnectorConfig::Caldav(c));
        }
        for c in self.list_matrix_connectors(company_slug)? {
            out.push(ConnectorConfig::Matrix(c));
        }
        for c in self.list_smtp_connectors(company_slug)? {
            out.push(ConnectorConfig::Smtp(c));
        }
        for c in self.list_vector_store_connectors(company_slug)? {
            out.push(ConnectorConfig::VectorStore(c));
        }
        for c in self.list_stalwart_connectors(company_slug)? {
            out.push(ConnectorConfig::Stalwart(c));
        }
        for c in self.list_visio_connectors(company_slug)? {
            out.push(ConnectorConfig::Visio(c));
        }
        for c in self.list_ciso_assistant_connectors(company_slug)? {
            out.push(ConnectorConfig::CisoAssistant(c));
        }
        for c in self.list_text_mirror_connectors(company_slug)? {
            out.push(ConnectorConfig::TextMirror(c));
        }
        Ok(out)
    }

    /// Remove a specific connector (and the company's link to it).
    ///
    /// For label-scoped connectors (every kind but pennylane), a missing `label` means
    /// `"default"`. For the single-instance connector (pennylane), `label` is ignored.
    pub fn remove_connector(
        &self,
        company_slug: &str,
        connector_type: &str,
        label: Option<&str>,
    ) -> Result<()> {
        // Was 11 near-identical match arms, one per connector kind, each differing only in
        // the literal kind string passed straight back into `connector_iri`. The kind names
        // and their singleton/labelled shape now live in exactly one place —
        // `ALL_CONNECTOR_DESCRIPTORS` — so this collapses to the two shapes that actually
        // differ: singleton (no label) versus label-scoped (label, defaulting to "default").
        let descriptor = connector_descriptors()
            .into_iter()
            .find(|d| d.kind == connector_type)
            .ok_or_else(|| {
                ConfigGraphError::InvalidIri(format!(
                    "unknown connector type '{connector_type}' (expected erpnext|pennylane|forgejo|gitlab|o365|caldav|matrix|smtp|vector_store|stalwart|visio)"
                ))
            })?;
        let conn_iri = if descriptor.singleton {
            namespaces::connector_iri(descriptor.kind, company_slug, None)
        } else {
            namespaces::connector_iri(
                descriptor.kind,
                company_slug,
                Some(label.unwrap_or("default")),
            )
        };

        let conn_node = self.node(&conn_iri)?;
        let company_node = self.node(&namespaces::company_iri(company_slug))?;
        let has_connector_pred = self.node(&format!("{CORE_NS}hasConnector"))?;

        remove_subject_from_named_graph(self.store, &conn_node, &self.graph)?;

        self.store.remove_quad(
            &company_node,
            &has_connector_pred,
            &Term::NamedNode(conn_node),
            &self.graph,
        )?;
        Ok(())
    }

    // ── Group → Customer mapping ────────────────────────────────────────────

    /// Map a forge group/org path to a customer slug.
    pub fn set_group_customer_mapping(
        &self,
        company_slug: &str,
        connector_type: &str,
        connector_label: &str,
        group_path: &str,
        customer_slug: &str,
    ) -> Result<()> {
        let mapping_iri = namespaces::group_mapping_iri(
            connector_type,
            company_slug,
            connector_label,
            group_path,
        );
        let mapping_node = self.node(&mapping_iri)?;

        remove_subject_from_named_graph(self.store, &mapping_node, &self.graph)?;

        self.write_literal(
            &mapping_node,
            &format!("{CORE_NS}groupPath"),
            group_path,
            None,
        )?;
        self.write_literal(
            &mapping_node,
            &format!("{CORE_NS}mapsToCustomer"),
            customer_slug,
            None,
        )?;
        self.write_literal(
            &mapping_node,
            &format!("{CORE_NS}connectorType"),
            connector_type,
            None,
        )?;
        self.write_literal(
            &mapping_node,
            &format!("{CORE_NS}connectorLabel"),
            connector_label,
            None,
        )?;
        Ok(())
    }

    /// Resolve the customer for a group path, walking parent paths.
    ///
    /// For `"parent/child/grandchild"`, tries in order:
    /// `parent/child/grandchild`, `parent/child`, `parent`.
    pub fn get_customer_for_group(
        &self,
        company_slug: &str,
        connector_type: &str,
        connector_label: &str,
        group_path: &str,
    ) -> Result<Option<String>> {
        let mut path = group_path.to_string();
        loop {
            let mapping_iri =
                namespaces::group_mapping_iri(connector_type, company_slug, connector_label, &path);
            let sparql = format!(
                "SELECT ?customer WHERE {{ \
                 GRAPH <{CONFIG_GRAPH}> {{ \
                   <{mapping_iri}> <{CORE_NS}mapsToCustomer> ?customer \
                 }} }}"
            );
            let rows = self.store.select(&sparql)?;
            if let Some(row) = rows.first()
                && let Some(customer) = col(row, "customer")
            {
                return Ok(Some(customer));
            }
            match path.rsplit_once('/') {
                Some((parent, _)) => path = parent.to_string(),
                None => return Ok(None),
            }
        }
    }

    /// List all group→customer mappings for a connector.
    pub fn list_group_mappings(
        &self,
        _company_slug: &str,
        connector_type: &str,
        connector_label: &str,
    ) -> Result<Vec<(String, String)>> {
        let sparql = format!(
            "SELECT ?groupPath ?customer WHERE {{ \
             GRAPH <{CONFIG_GRAPH}> {{ \
               ?m <{CORE_NS}connectorType> \"{connector_type}\" ; \
                  <{CORE_NS}connectorLabel> \"{connector_label}\" ; \
                  <{CORE_NS}groupPath> ?groupPath ; \
                  <{CORE_NS}mapsToCustomer> ?customer \
             }} }}"
        );
        self.store
            .select(&sparql)?
            .into_iter()
            .map(|row| {
                Ok((
                    col(&row, "groupPath").unwrap_or_default(),
                    col(&row, "customer").unwrap_or_default(),
                ))
            })
            .collect()
    }

    // ── helpers ───────────────────────────────────────────────────────────────

    fn require_company(&self, slug: &str) -> Result<()> {
        if self.get_company(slug)?.is_none() {
            return Err(ConfigGraphError::InvalidIri(format!(
                "company '{slug}' not found in config graph — add it first with `config company add`"
            )));
        }
        Ok(())
    }
}

// ── SPARQL result helpers ─────────────────────────────────────────────────────

/// Extract a named column from a SPARQL result row, stripping N-Triples quoting.
fn col(row: &[(String, String)], name: &str) -> Option<String> {
    row.iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| literal_str(v).to_string())
}

/// Strip N-Triples literal quotes:
/// `"value"` → `value`, `"value"^^<type>` → `value`
fn literal_str(s: &str) -> &str {
    if let Some(inner) = s.strip_prefix('"') {
        // Find the matching closing quote (handles ^^type and @lang suffixes).
        if let Some(pos) = inner.rfind('"') {
            &inner[..pos]
        } else {
            inner
        }
    } else {
        s
    }
}

/// The stored `vectorStoreKind` as a variant.
///
/// **The `_` arm is a known defect and is not this change's to fix.** Anything
/// unrecognised — including a kind written by a newer binary — reads back as
/// `InMemory`, which is an empty store dressed as a valid answer: exactly the
/// failure `contreforts-vecdb#15` names. Adding `chroma` here closes the case
/// that would otherwise be introduced by `contreforts-kg#9` itself; making the
/// fallback an error is a signature change (`-> Result`) with its own callers
/// to consider, filed separately.
fn parse_vector_store_kind(s: Option<&str>) -> VectorStoreKind {
    match s {
        Some("pgvector") => VectorStoreKind::Pgvector,
        Some("chroma") => VectorStoreKind::Chroma,
        _ => VectorStoreKind::InMemory,
    }
}

fn parse_channel_ref(s: &str) -> Option<ChannelRef> {
    let (kind, label) = s.split_once(':')?;
    if kind.is_empty() || label.is_empty() {
        return None;
    }
    Some(ChannelRef {
        kind: kind.to_string(),
        label: label.to_string(),
    })
}

#[cfg(test)]
mod tests {
    //! Two private-helper tests carried forward inline from `contreforts-kg/src/config_graph.rs`'s
    //! own `#[cfg(test)]` module (contreforts/contreforts-workspace#58, ruling 2): both call the
    //! private `ConfigGraph::connector_instance_graph` directly, which is unreachable from an
    //! external `tests/` crate. Every other test in that module either moved to
    //! `contreforts-config/tests/config_graph.rs` or is accounted for in this task's report --
    //! see the coverage table there.
    use super::*;
    use contreforts_core::namespaces::CONFIG_GRAPH;

    fn setup() -> (tempfile::TempDir, ConfigStore, &'static str) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ConfigStore::open(dir.path().join("config_store")).expect("store opens");
        let cg = ConfigGraph::new(&store, ConnectorDeclarations::none());
        cg.add_company(&CompanyConfig {
            slug: "acme".to_string(),
            name: "Acme".to_string(),
        })
        .unwrap();
        (dir, store, "acme")
    }

    /// Verbatim (content-preserving) reproduction of
    /// `contreforts-connector-forgejo/declaration.ttl:185-224`'s `sh:targetClass`/`sh:path`/
    /// `sh:datatype`/`sh:pattern` -- identical in content to `crates/contreforts-kg/src/
    /// config_graph.rs`'s inline test module's own `FORGEJO_DECLARATION_TTL` const.
    const FORGEJO_DECLARATION_TTL: &str = r#"
        @prefix sh:      <http://www.w3.org/ns/shacl#> .
        @prefix xsd:     <http://www.w3.org/2001/XMLSchema#> .
        @prefix forgejo: <https://contreforts.ds-labs.org/ontologies/forgejo#> .

        forgejo:ForgejoConnectorShape a sh:NodeShape ;
            sh:targetClass forgejo:ForgejoConnector ;
            sh:property [
                sh:path forgejo:label ;
                sh:datatype xsd:string ;
                sh:minCount 1 ;
                sh:maxCount 1 ;
            ] ;
            sh:property [
                sh:path forgejo:instanceUrl ;
                sh:datatype xsd:string ;
                sh:minCount 1 ;
                sh:maxCount 1 ;
                sh:pattern "^https?://[^\\s]+$" ;
            ] ;
            sh:property [
                sh:path forgejo:token ;
                sh:datatype xsd:string ;
                sh:minCount 1 ;
                sh:maxCount 1 ;
            ] .
    "#;

    fn term_plain(term: TermRef<'_>) -> String {
        match term {
            TermRef::NamedNode(n) => n.as_str().to_string(),
            TermRef::Literal(l) => l.value().to_string(),
            other => other.to_string(),
        }
    }

    /// `(predicate, plain object)` pairs of an in-memory validation `Graph`, sorted.
    fn graph_triples(g: &Graph) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = g
            .iter()
            .map(|t| (t.predicate.as_str().to_string(), term_plain(t.object)))
            .collect();
        v.sort();
        v
    }

    /// `(predicate, plain object)` pairs actually stored for `subject` in `graph`, sorted --
    /// read straight off the store, independent of `ConfigGraph`'s own query helpers.
    fn stored_triples(
        store: &ConfigStore,
        subject: &NamedNode,
        graph: &NamedNode,
    ) -> Vec<(String, String)> {
        let quads: Vec<_> = store
            .inner()
            .quads_for_pattern(Some(subject.into()), None, None, Some(graph.into()))
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        let mut v: Vec<(String, String)> = quads
            .into_iter()
            .map(|q| {
                (
                    q.predicate.as_str().to_string(),
                    term_plain(q.object.as_ref()),
                )
            })
            .collect();
        v.sort();
        v
    }

    #[test]
    // contreforts-kg#19: "if the validated instance is not identical to the written one, the
    // check is theatre." `write_connector` builds both the validated `Graph` and the stored
    // triples from the same `resolved_fields` list (see `write_connector`'s own comment) --
    // this asserts that guarantee holds by rebuilding the instance graph independently (via the
    // same `connector_instance_graph` helper) and comparing it, triple for triple, against what
    // actually landed in the store. A future edit that made the store-write loop diverge from
    // `connector_instance_graph` -- a different literal encoding, or a field written on one path
    // but not the other -- would fail this assertion.
    fn connector_write_validates_exactly_what_it_writes() {
        let (_dir, store, slug) = setup();
        let validator =
            ConnectorValidator::new(FORGEJO_DECLARATION_TTL, &all_connector_kinds()).unwrap();
        let cg = ConfigGraph::with_validator(&store, validator.declarations(), &validator);

        cg.set_forgejo_connector(
            slug,
            &ForgejoConnectorConfig {
                label: "main".into(),
                url: "https://git.example.com".into(),
                token: "tok-abc".into(),
            },
        )
        .unwrap();

        let conn_iri = namespaces::connector_iri("forgejo", slug, Some("main"));
        let conn_node = NamedNode::new(&conn_iri).unwrap();
        let graph_node = NamedNode::new(CONFIG_GRAPH).unwrap();

        // Forgejo's real declaration (`FORGEJO_DECLARATION_TTL`) marks all three fields
        // `sh:datatype xsd:string` -- `None` here is deliberate, not an oversight:
        // `Literal::new_typed_literal(value, xsd:string)` collapses to the exact same
        // `LiteralContent::String` a plain literal is (oxrdf's `Literal::new_typed_literal`),
        // so passing `None` and passing the `xsd:string` IRI produce byte-identical terms --
        // this rebuild is faithful to what `write_connector` actually stores either way.
        const FORGEJO_NS: &str = "https://contreforts.ds-labs.org/ontologies/forgejo#";
        let resolved_fields: Vec<(String, &str, Option<&str>)> = vec![
            (format!("{FORGEJO_NS}label"), "main", None),
            (
                format!("{FORGEJO_NS}instanceUrl"),
                "https://git.example.com",
                None,
            ),
            (format!("{FORGEJO_NS}token"), "tok-abc", None),
        ];
        let instance = cg
            .connector_instance_graph(
                &conn_iri,
                &format!("{FORGEJO_NS}ForgejoConnector"),
                &resolved_fields,
            )
            .unwrap();

        assert_eq!(
            stored_triples(&store, &conn_node, &graph_node),
            graph_triples(&instance),
        );
    }

    /// Deliberately synthetic: no real declaration has a numeric field yet (only forgejo is
    /// declared at all, and every one of its fields is `xsd:string`), so this is the minimum
    /// shape needed to actually exercise the `sh:datatype xsd:integer` path this issue adds.
    const VECTOR_STORE_INTEGER_DECLARATION_TTL: &str = r#"
        @prefix sh:  <http://www.w3.org/ns/shacl#> .
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
        @prefix vs:  <https://contreforts.ds-labs.org/ontologies/vectorstore#> .

        vs:VectorStoreConnectorShape a sh:NodeShape ;
            sh:targetClass vs:VectorStoreConnector ;
            sh:property [
                sh:path vs:label ;
                sh:datatype xsd:string ;
                sh:minCount 1 ;
                sh:maxCount 1 ;
            ] ;
            sh:property [
                sh:path vs:vectorStoreKind ;
                sh:datatype xsd:string ;
                sh:minCount 1 ;
                sh:maxCount 1 ;
            ] ;
            sh:property [
                sh:path vs:instanceUrl ;
            ] ;
            sh:property [
                sh:path vs:tableName ;
            ] ;
            sh:property [
                sh:path vs:dimension ;
                sh:datatype xsd:integer ;
                sh:minCount 1 ;
                sh:maxCount 1 ;
            ] ;
            sh:property [
                sh:path vs:columnType ;
                sh:datatype xsd:string ;
                sh:minCount 1 ;
                sh:maxCount 1 ;
            ] ;
            sh:property [
                sh:path vs:adminUrl ;
                sh:datatype xsd:string ;
                sh:maxCount 1 ;
            ] .
    "#;

    /// `(predicate, datatype IRI)` pairs actually stored for `subject` in `graph`.
    fn stored_datatypes(
        store: &ConfigStore,
        subject: &NamedNode,
        graph: &NamedNode,
    ) -> Vec<(String, String)> {
        let quads: Vec<_> = store
            .inner()
            .quads_for_pattern(Some(subject.into()), None, None, Some(graph.into()))
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        let mut v: Vec<(String, String)> = quads
            .into_iter()
            .filter_map(|q| match q.object {
                Term::Literal(l) => Some((
                    q.predicate.as_str().to_string(),
                    l.datatype().as_str().to_string(),
                )),
                _ => None,
            })
            .collect();
        v.sort();
        v
    }

    /// Same as `stored_datatypes`, for an in-memory validation `Graph` rather than the store.
    fn graph_datatypes(g: &Graph) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = g
            .iter()
            .filter_map(|t| match t.object {
                TermRef::Literal(l) => Some((
                    t.predicate.as_str().to_string(),
                    l.datatype().as_str().to_string(),
                )),
                _ => None,
            })
            .collect();
        v.sort();
        v
    }

    #[test]
    // The issue's second bullet under "Tests": "The validated instance and the written triples
    // are literal-for-literal identical, including datatypes." Unlike
    // `connector_write_validates_exactly_what_it_writes` above (forgejo, `xsd:string` only --
    // which `Literal::new_typed_literal` collapses to a plain literal regardless of whether
    // `write_connector` threads a datatype through *correctly*, so that test alone cannot catch
    // a broken datatype path), this uses the synthetic `xsd:integer` declaration so a real
    // divergence -- `write_literal` and `connector_instance_graph` encoding `dimension`
    // differently -- would actually fail this assertion.
    fn connector_instance_graph_matches_typed_write() {
        let (_dir, store, slug) = setup();
        let validator =
            ConnectorValidator::new(VECTOR_STORE_INTEGER_DECLARATION_TTL, &all_connector_kinds())
                .unwrap();
        let cg = ConfigGraph::with_validator(&store, validator.declarations(), &validator);

        cg.set_vector_store_connector(
            slug,
            &VectorStoreConnectorConfig {
                label: "primary".into(),
                kind: VectorStoreKind::Pgvector,
                url: None,
                table: Some("chunks".into()),
                collection: None,
                credential_ref: None,
                dimension: 1536,
                column_type: VectorStoreColumnType::Vector,
                admin_url: None,
            },
        )
        .unwrap();

        let conn_iri = namespaces::connector_iri("vector_store", slug, Some("primary"));
        let conn_node = NamedNode::new(&conn_iri).unwrap();
        let graph_node = NamedNode::new(CONFIG_GRAPH).unwrap();

        const VS_NS: &str = "https://contreforts.ds-labs.org/ontologies/vectorstore#";
        const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
        const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
        let resolved_fields: Vec<(String, &str, Option<&str>)> = vec![
            (format!("{VS_NS}label"), "primary", Some(XSD_STRING)),
            (
                format!("{VS_NS}vectorStoreKind"),
                "pgvector",
                Some(XSD_STRING),
            ),
            (format!("{VS_NS}tableName"), "chunks", None),
            (format!("{VS_NS}dimension"), "1536", Some(XSD_INTEGER)),
            (format!("{VS_NS}columnType"), "vector", Some(XSD_STRING)),
        ];
        let instance = cg
            .connector_instance_graph(
                &conn_iri,
                &format!("{VS_NS}VectorStoreConnector"),
                &resolved_fields,
            )
            .unwrap();

        // Values (lexical form) match, as before contreforts-kg#25...
        assert_eq!(
            stored_triples(&store, &conn_node, &graph_node),
            graph_triples(&instance),
        );
        // ...and now, crucially, so do the datatypes -- this is the assertion that would catch
        // a `connector_instance_graph`/`write_connector` divergence the lexical-only comparison
        // above cannot.
        assert_eq!(
            stored_datatypes(&store, &conn_node, &graph_node),
            graph_datatypes(&instance),
        );
        // And directly: dimension really is xsd:integer in the store, not xsd:string.
        assert!(
            stored_datatypes(&store, &conn_node, &graph_node)
                .contains(&(format!("{VS_NS}dimension"), XSD_INTEGER.to_string())),
            "dimension must be stored as xsd:integer"
        );
    }
}
