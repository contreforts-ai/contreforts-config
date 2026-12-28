//! The connectors' secrets, encrypted beside the store.
//!
//! With them ([`crate::ConfigStore::open_with_secrets`]) the graph never holds a secret: its
//! triple points at an entry of a second store, in the datadir's `secrets` directory: a
//! contreforts-oxdb vault, encrypted as a whole under the 32 bytes of a key file. An entry is a graph
//! of its own, which holds the triple as it would be without encryption. So pointing another triple
//! at it gives nothing.
//!
//! The two directories can't change in one step. So a new secret is on disk before the graph points
//! at it, and an old one is deleted after the graph has stopped pointing at it: whenever the program
//! stops, what the graph points at is there. What nothing points at is deleted at the next start.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use contreforts_core::namespaces::{CONFIG_GRAPH, CORE_NS};
use contreforts_oxdb::io::{RdfFormat, RdfParser};
use contreforts_oxdb::model::{
    BlankNode, Graph, GraphName, GraphNameRef, Literal, NamedNode, NamedNodeRef, NamedOrBlankNode,
    Quad, Term, TermRef, Triple,
};
use contreforts_oxdb::{StorageError, Store, VaultKey, VaultPolicy};
use zeroize::Zeroizing;

use crate::{Change, ConfigStoreError};

/// What the graph holds in place of a secret: this and the id of its entry.
const REFERENCE: &str = "urn:contreforts:secret:";
/// The empty graph that is there once the store beside is known to hold a configuration.
const IN_USE: NamedNodeRef<'_> = NamedNodeRef::new_unchecked("urn:contreforts:secrets-in-use");

/// The secret fields of the connector kinds this crate knows, when no declaration is in force for
/// the kind: they are then stored under `CORE_NS`.
const CORE_SECRETS: &[&str] = &[
    "accessToken",
    "adminPass",
    "adminUrl",
    "apiKey",
    "apiSecret",
    "clientSecret",
    "kuttApiKey",
    "password",
    "refreshToken",
    "serviceApiKey",
    "smtpPassword",
    "token",
];

const DECLARED_SECRET: NamedNodeRef<'_> =
    NamedNodeRef::new_unchecked("https://contreforts.ds-labs.org/ontologies/declaration#secret");
const SH_PATH: NamedNodeRef<'_> = NamedNodeRef::new_unchecked("http://www.w3.org/ns/shacl#path");
const SH_TARGET_CLASS: NamedNodeRef<'_> =
    NamedNodeRef::new_unchecked("http://www.w3.org/ns/shacl#targetClass");

/// Whether `value`, read from the graph, stands for a secret kept elsewhere.
pub(crate) fn is_reference(value: &str) -> bool {
    value.starts_with(REFERENCE)
}

fn reference(term: &Term) -> Option<&str> {
    match term {
        Term::NamedNode(n) => n.as_str().strip_prefix(REFERENCE),
        _ => None,
    }
}

/// Which predicates hold secrets.
#[derive(Default)]
pub(crate) struct SecretFields {
    predicates: HashSet<String>,
    /// The connector classes that were declared.
    classes: HashSet<String>,
}

impl SecretFields {
    /// Reads them from the connectors' SHACL declarations: the paths of the properties with
    /// `contreforts:secret true`.
    pub(crate) fn from_declarations(ttl: &str) -> Result<Self, ConfigStoreError> {
        let invalid = |reason: String| ConfigStoreError::SecretDeclarations { reason };
        let graph = RdfParser::from_format(RdfFormat::Turtle)
            .for_slice(ttl)
            .map(|quad| quad.map(Triple::from))
            .collect::<Result<Graph, _>>()
            .map_err(|e| invalid(e.to_string()))?;
        let mut predicates: HashSet<String> = CORE_SECRETS
            .iter()
            .map(|name| format!("{CORE_NS}{name}"))
            .collect();
        for property in graph.triples_for_predicate(DECLARED_SECRET) {
            match property.object {
                TermRef::Literal(l) if ["true", "1"].contains(&l.value()) => {}
                TermRef::Literal(l) if ["false", "0"].contains(&l.value()) => continue,
                other => return Err(invalid(format!("contreforts:secret is {other}"))),
            }
            match graph.object_for_subject_predicate(property.subject, SH_PATH) {
                Some(TermRef::NamedNode(path)) => predicates.insert(path.as_str().to_string()),
                _ => {
                    return Err(invalid(format!(
                        "{} is secret and its sh:path is not an IRI",
                        property.subject
                    )));
                }
            };
        }
        let classes = graph
            .triples_for_predicate(SH_TARGET_CLASS)
            .filter_map(|t| match t.object {
                TermRef::NamedNode(class) => Some(class.as_str().to_string()),
                _ => None,
            })
            .collect();
        Ok(Self {
            predicates,
            classes,
        })
    }

    pub(crate) fn declares(&self, class: &str) -> bool {
        self.classes.contains(class)
    }
}

/// The 32 bytes of a key file.
pub(crate) struct Key(Zeroizing<[u8; 32]>);

impl Key {
    pub(crate) fn read(path: &Path) -> Result<Self, ConfigStoreError> {
        let error = |reason: String| ConfigStoreError::SecretsKey {
            path: path.to_path_buf(),
            reason,
        };
        let mut file = std::fs::File::open(path).map_err(|e| error(e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = file.metadata().map_err(|e| error(e.to_string()))?;
            let mode = metadata.permissions().mode();
            if mode & 0o007 != 0 {
                return Err(error(format!(
                    "its permissions, {:03o}, give access to everyone: use 600 or 440",
                    mode & 0o777
                )));
            }
        }
        // One byte more than a key, to notice a longer file.
        let mut bytes = Zeroizing::new([0; 33]);
        let mut len = 0;
        while len < bytes.len() {
            match file.read(&mut bytes[len..]) {
                Ok(0) => break,
                Ok(n) => len += n,
                Err(e) => return Err(error(e.to_string())),
            }
        }
        if len != 32 {
            return Err(error(
                "it must hold exactly 32 bytes (head -c 32 /dev/urandom)".to_string(),
            ));
        }
        let mut key = Zeroizing::new([0; 32]);
        key.copy_from_slice(&bytes[..32]);
        Ok(Self(key))
    }
}

/// The vault, and which fields go there.
pub(crate) struct Secrets {
    store: Store,
    key: Key,
    fields: SecretFields,
    path: PathBuf,
}

/// A change to the graph whose secrets are in the vault, and what to delete there once it is made.
pub(crate) struct Sealed {
    pub(crate) change: Change,
    replaced: Vec<String>,
}

impl Secrets {
    pub(crate) fn open(
        path: &Path,
        key: Key,
        fields: SecretFields,
    ) -> Result<Self, ConfigStoreError> {
        let vault_key = VaultKey::new(*key.0);
        let store = Store::open_with_vault(path, &vault_key, &VaultPolicy::everything())
            .map_err(|e| vault_error(path, e))?;
        Ok(Self {
            store,
            key,
            fields,
            path: path.to_path_buf(),
        })
    }

    pub(crate) fn fields(&self) -> &SecretFields {
        &self.fields
    }

    fn error(&self, reason: impl ToString) -> ConfigStoreError {
        vault_error(&self.path, reason)
    }

    /// Whether the store beside once held a configuration that may point here.
    pub(crate) fn in_use(&self) -> Result<bool, ConfigStoreError> {
        self.store
            .contains_named_graph(IN_USE)
            .map_err(|e| self.error(e))
    }

    pub(crate) fn set_in_use(&self) -> Result<(), ConfigStoreError> {
        self.store
            .insert_named_graph(IN_USE)
            .map_err(|e| self.error(e))
    }

    /// Puts the secrets `change` writes in the vault, on disk when this returns, and gives the
    /// change to make to the graph instead. `held` gives what the graph holds for a subject and a
    /// predicate.
    pub(crate) fn seal(
        &self,
        mut change: Change,
        held: impl Fn(&Quad) -> Result<Vec<Quad>, ConfigStoreError>,
    ) -> Result<Sealed, ConfigStoreError> {
        // A secret is removed by its value, as any other.
        let mut pointers = Vec::new();
        for quad in &change.remove {
            if !self.is_secret(quad) || reference(&quad.object).is_some() {
                continue;
            }
            for candidate in held(quad)? {
                if reference(&candidate.object).is_some()
                    && *self.value(&candidate)? == *text(&quad.object)
                {
                    pointers.push(candidate);
                }
            }
        }
        change.remove.extend(pointers);

        let mut entries = Vec::new();
        let mut kept = HashSet::new();
        for quad in &mut change.insert {
            if !in_config_graph(quad) {
                continue;
            }
            let secret = if let Some(id) = reference(&quad.object) {
                if self.open_entry(id, quad)?.is_some() {
                    kept.insert(id.to_string());
                    continue;
                }
                // A subject that is renamed takes its secrets along.
                let moved = change.remove.iter().find(|r| r.object == quad.object);
                let moved = moved.ok_or_else(|| missing(quad))?;
                self.value(moved)?
            } else if self.is_secret(quad) {
                Zeroizing::new(text(&quad.object).to_string())
            } else if is_reference(text(&quad.object)) {
                return Err(ConfigStoreError::ReservedValue);
            } else {
                continue;
            };
            let id = BlankNode::default().into_string();
            let pointer = pointer(&id);
            entries.push(Quad::new(
                quad.subject.clone(),
                quad.predicate.clone(),
                Literal::new_simple_literal(secret.as_str()),
                pointer.clone(),
            ));
            quad.object = pointer.into();
        }
        if !entries.is_empty() {
            self.store.extend(entries).map_err(|e| self.error(e))?;
        }
        let replaced = change
            .remove
            .iter()
            .filter(|quad| in_config_graph(quad))
            .filter_map(|quad| reference(&quad.object))
            .filter(|id| !kept.contains(*id))
            .map(str::to_string)
            .collect();
        Ok(Sealed { change, replaced })
    }

    /// Deletes the entries `ids`. One that stays does no harm: the next start deletes it.
    fn forget(&self, ids: &[String]) {
        let delete = || -> Result<(), StorageError> {
            let mut transaction = self.store.start_transaction()?;
            for id in ids {
                transaction.remove_named_graph(&pointer(id))?;
            }
            transaction.commit()
        };
        if ids.is_empty() {
            return;
        }
        if let Err(error) = delete() {
            tracing::warn!(path = %self.path.display(), %error, "config store: replaced secrets are still in the vault");
        }
    }

    /// Deletes what a change that is now made has replaced.
    pub(crate) fn made(&self, replaced: &Sealed) {
        self.forget(&replaced.replaced);
    }

    /// The secret the graph holds as `value` for `subject` and `predicate`.
    pub(crate) fn reveal(
        &self,
        subject: &str,
        predicate: &str,
        value: &str,
    ) -> Result<String, ConfigStoreError> {
        let missing = || ConfigStoreError::MissingSecret {
            subject: subject.to_string(),
            predicate: predicate.to_string(),
        };
        let id = value.strip_prefix(REFERENCE).ok_or_else(missing)?;
        let entry = self.entry(id)?.ok_or_else(missing)?;
        if crate::secrets::subject(&entry) != subject || entry.predicate.as_str() != predicate {
            return Err(missing());
        }
        Ok(text(&entry.object).to_string())
    }

    /// Checks that every reference in `quads` leads to its secret, then deletes the entries that
    /// none leads to.
    pub(crate) fn check_and_sweep(&self, quads: &[Quad]) -> Result<(), ConfigStoreError> {
        let mut used = HashSet::new();
        for quad in quads {
            if let Some(id) = reference(&quad.object) {
                self.open_entry(id, quad)?.ok_or_else(|| missing(quad))?;
                used.insert(id);
            }
        }
        let mut unused = self.ids()?;
        unused.retain(|id| !used.contains(id.as_str()));
        self.forget(&unused);
        Ok(())
    }

    /// Those of `quads` whose secret is in clear.
    pub(crate) fn in_clear(&self, quads: Vec<Quad>) -> Vec<Quad> {
        let clear = |q: &Quad| self.is_secret(q) && reference(&q.object).is_none();
        quads.into_iter().filter(clear).collect()
    }

    /// Copies what is in the vault now to a new one at `path`, with the same key.
    pub(crate) fn copy_to(&self, path: &Path) -> Result<(), ConfigStoreError> {
        let copy = Self::open(path, Key(self.key.0.clone()), SecretFields::default())?;
        let entries = self.store.iter().collect::<Result<Vec<_>, _>>();
        let entries = entries.map_err(|e| self.error(e))?;
        copy.store.extend(entries).map_err(|e| copy.error(e))?;
        copy.set_in_use()
    }

    fn is_secret(&self, quad: &Quad) -> bool {
        in_config_graph(quad) && self.fields.predicates.contains(quad.predicate.as_str())
    }

    fn ids(&self) -> Result<Vec<String>, ConfigStoreError> {
        let mut ids = Vec::new();
        for graph in self.store.named_graphs() {
            if let NamedOrBlankNode::NamedNode(graph) = graph.map_err(|e| self.error(e))?
                && let Some(id) = graph.as_str().strip_prefix(REFERENCE)
            {
                ids.push(id.to_string());
            }
        }
        Ok(ids)
    }

    /// The triple that the entry `id` keeps.
    fn entry(&self, id: &str) -> Result<Option<Quad>, ConfigStoreError> {
        let graph = pointer(id);
        let graph = GraphNameRef::from(&graph);
        self.store
            .quads_for_pattern(None, None, None, Some(graph))
            .next()
            .transpose()
            .map_err(|e| self.error(e))
    }

    /// The secret of the entry `id`, if there is one and it belongs to `quad`.
    fn open_entry(
        &self,
        id: &str,
        quad: &Quad,
    ) -> Result<Option<Zeroizing<String>>, ConfigStoreError> {
        Ok(self
            .entry(id)?
            .filter(|e| e.subject == quad.subject && e.predicate == quad.predicate)
            .map(|e| Zeroizing::new(text(&e.object).to_string())))
    }

    /// The secret `quad` points at.
    fn value(&self, quad: &Quad) -> Result<Zeroizing<String>, ConfigStoreError> {
        let id = reference(&quad.object).ok_or_else(|| missing(quad))?;
        self.open_entry(id, quad)?.ok_or_else(|| missing(quad))
    }
}

/// An error if one of `quads` points at a secret, for a store opened without them.
pub(crate) fn refuse_references(quads: &[Quad], path: &Path) -> Result<(), ConfigStoreError> {
    if quads.iter().any(|quad| reference(&quad.object).is_some()) {
        return Err(ConfigStoreError::SecretsKeyRequired {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

/// The name of the entry `id`, which the graph holds in place of the secret.
fn pointer(id: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("{REFERENCE}{id}"))
}

fn vault_error(path: &Path, reason: impl ToString) -> ConfigStoreError {
    ConfigStoreError::Secrets {
        path: path.to_path_buf(),
        reason: reason.to_string(),
    }
}

fn missing(quad: &Quad) -> ConfigStoreError {
    ConfigStoreError::MissingSecret {
        subject: subject(quad).to_string(),
        predicate: quad.predicate.as_str().to_string(),
    }
}

fn in_config_graph(quad: &Quad) -> bool {
    matches!(&quad.graph_name, GraphName::NamedNode(g) if g.as_str() == CONFIG_GRAPH)
}

fn subject(quad: &Quad) -> &str {
    match &quad.subject {
        NamedOrBlankNode::NamedNode(n) => n.as_str(),
        NamedOrBlankNode::BlankNode(b) => b.as_str(),
    }
}

/// What [`crate::ConfigStore::select`] gives for `term`.
fn text(term: &Term) -> &str {
    match term {
        Term::NamedNode(n) => n.as_str(),
        Term::BlankNode(b) => b.as_str(),
        Term::Literal(l) => l.value(),
        #[allow(unreachable_patterns)]
        _ => "",
    }
}
