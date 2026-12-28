//! Changes to stored data that [`ConfigStore::open`] makes for a newer version of this crate.

use contreforts_oxdb::model::{GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term};
use tracing::info;

use contreforts_core::namespaces::{CONFIG_GRAPH, DATA_NS, RDF};

use crate::{Change, ConfigStore, ConfigStoreError};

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
/// is where the typed and declared readers look for it. It is one transaction, and the move
/// is logged.
///
/// Idempotent: a graph with nothing at a two-segment ERPNext IRI is left untouched. Called by
/// [`ConfigStore::open`], so every process start applies it, and on the Turtle files of an earlier
/// version before they are imported.
///
/// # Errors
///
/// [`ConfigStoreError::LegacyErpNextLabelTaken`] when `connector/erpnext/{slug}/default` already
/// holds an instance. Nothing is changed for any company in that case.
pub fn relabel_singleton_erpnext_connectors(
    config_store: &ConfigStore,
) -> Result<usize, ConfigStoreError> {
    let _writing = config_store.lock_writes();
    let store = config_store.inner();
    let graph = NamedNode::new(CONFIG_GRAPH).expect("CONFIG_GRAPH is a valid IRI");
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

    let mut change = Change::default();
    for ((legacy, label), target) in moves.iter().zip(&targets) {
        let as_subject: Vec<Quad> = store
            .quads_for_pattern(Some(legacy.into()), None, None, Some((&graph).into()))
            .collect::<Result<_, _>>()?;
        let as_object: Vec<Quad> = store
            .quads_for_pattern(None, None, Some(legacy.into()), Some((&graph).into()))
            .collect::<Result<_, _>>()?;
        for quad in &as_subject {
            change.remove.push(quad.clone());
            change.insert.push(Quad::new(
                target.clone(),
                quad.predicate.clone(),
                quad.object.clone(),
                quad.graph_name.clone(),
            ));
        }
        for quad in &as_object {
            change.remove.push(quad.clone());
            change.insert.push(Quad::new(
                quad.subject.clone(),
                quad.predicate.clone(),
                target.clone(),
                quad.graph_name.clone(),
            ));
        }
        change.insert.push(Quad::new(
            target.clone(),
            label.clone(),
            Literal::new_simple_literal(DEFAULT_LABEL),
            GraphName::NamedNode(graph.clone()),
        ));
        info!(
            legacy = %legacy.as_str(),
            target = %target.as_str(),
            "ERPNext is a labelled connector kind: moved the instance stored at {} to the label \
             '{DEFAULT_LABEL}'",
            legacy.as_str(),
        );
    }
    config_store.apply(change)?;
    Ok(moves.len())
}
