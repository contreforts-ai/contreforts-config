//! SHACL declarations for the config-only connector kinds, `smtp` and `matrix`.
//!
//! Every other kind is declared by its connector crate and reaches a host through
//! `contreforts-product`. These two have no connector crate, so they ship here. A host adds
//! them to the shapes it hands to `ConnectorValidator::new`, next to the product
//! declarations:
//!
//! ```ignore
//! let shapes = format!("{PRODUCT_GRAPH_TTL}\n{}", contreforts_config::declarations::all());
//! let validator = ConnectorValidator::new(&shapes, &all_connector_kinds())?;
//! ```
//!
//! **Namespace.** Once a host's declarations cover a kind, `ConfigGraph` reads and writes that
//! kind's fields in the declared namespace (`.../ontologies/smtp#`, `.../ontologies/matrix#`)
//! instead of `CORE_NS`. Instances written by a host without these declarations stay under
//! `CORE_NS` and are not visible to a host with them, the same transition every declared
//! connector made under D2.

/// The `smtp` kind: `SmtpConnectorConfig` (`label`, `smtpHost`, `smtpPort`, `smtpTls`,
/// `fromAddress`, `smtpUsername`, `smtpPassword`). `smtpPassword` is secret.
pub const SMTP_DECLARATION_TTL: &str = include_str!("../declarations/smtp.ttl");

/// The `matrix` kind: `MatrixConnectorConfig` (`label`, `homeserverUrl`, `accessToken`,
/// `userId`, `deviceId`). `accessToken` is secret.
pub const MATRIX_DECLARATION_TTL: &str = include_str!("../declarations/matrix.ttl");

/// Both declarations, as one Turtle document to append to a host's shapes graph.
pub fn all() -> String {
    format!("{SMTP_DECLARATION_TTL}\n{MATRIX_DECLARATION_TTL}")
}
