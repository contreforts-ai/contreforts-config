//! The `smtp` and `matrix` declarations shipped with this crate (`declarations` module):
//! they are valid declarations, digest into form schemas with the right secret flags, and a
//! host can add them to a `ConnectorValidator` and round-trip instances through `ConfigGraph`.

use contreforts_config::declarations::{self, MATRIX_DECLARATION_TTL, SMTP_DECLARATION_TTL};
use contreforts_config::error::ConfigGraphError;
use contreforts_config::{
    CompanyConfig, ConfigGraph, ConfigStore, MatrixConnectorConfig, SmtpConnectorConfig,
    SmtpTlsMode, all_connector_kinds,
};
use contreforts_declaration::{ConnectorDeclarations, ConnectorValidator, form_schemas, validate};

fn setup() -> (tempfile::TempDir, ConfigStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = ConfigStore::open(dir.path().join("config_store")).expect("store opens");
    ConfigGraph::new(&store, ConnectorDeclarations::none())
        .add_company(&CompanyConfig {
            slug: "acme".into(),
            name: "Acme".into(),
        })
        .unwrap();
    (dir, store)
}

fn secret_fields(ttl: &str) -> Vec<(String, bool)> {
    let schemas = form_schemas(ttl).unwrap_or_else(|e| panic!("form_schemas failed: {e:?}"));
    assert_eq!(schemas.len(), 1);
    let mut fields: Vec<(String, bool)> = schemas[0]
        .groups
        .iter()
        .flat_map(|g| g.fields.iter())
        .map(|f| (f.id.clone(), f.secret))
        .collect();
    fields.sort();
    fields
}

#[test]
fn both_declarations_validate() {
    validate(SMTP_DECLARATION_TTL).unwrap_or_else(|v| panic!("smtp: {v}"));
    validate(MATRIX_DECLARATION_TTL).unwrap_or_else(|v| panic!("matrix: {v}"));
}

#[test]
fn smtp_form_schema_marks_only_the_password_secret() {
    let schemas = form_schemas(SMTP_DECLARATION_TTL).unwrap();
    assert_eq!(schemas[0].kind, "smtp");
    assert_eq!(
        secret_fields(SMTP_DECLARATION_TTL),
        [
            ("fromAddress", false),
            ("label", false),
            ("smtpHost", false),
            ("smtpPassword", true),
            ("smtpPort", false),
            ("smtpTls", false),
            ("smtpUsername", false),
        ]
        .map(|(f, s)| (f.to_string(), s))
    );
}

#[test]
fn matrix_form_schema_marks_only_the_access_token_secret() {
    let schemas = form_schemas(MATRIX_DECLARATION_TTL).unwrap();
    assert_eq!(schemas[0].kind, "matrix");
    assert_eq!(
        secret_fields(MATRIX_DECLARATION_TTL),
        [
            ("accessToken", true),
            ("deviceId", false),
            ("homeserverUrl", false),
            ("label", false),
            ("userId", false),
        ]
        .map(|(f, s)| (f.to_string(), s))
    );
}

fn smtp(from: &str) -> SmtpConnectorConfig {
    SmtpConnectorConfig {
        label: "main".into(),
        host: "smtp.example.com".into(),
        port: 587,
        username: Some("bot".into()),
        password: Some("s3cret".into()),
        from_address: from.into(),
        tls: SmtpTlsMode::Starttls,
    }
}

fn matrix(homeserver: &str) -> MatrixConnectorConfig {
    MatrixConnectorConfig {
        label: "main".into(),
        homeserver_url: homeserver.into(),
        access_token: "syt_token".into(),
        device_id: None,
        user_id: Some("@bot:example.com".into()),
    }
}

#[test]
fn a_host_validator_covers_both_kinds_and_round_trips_instances() {
    let (_dir, store) = setup();
    let validator = ConnectorValidator::new(&declarations::all(), &all_connector_kinds())
        .expect("both declarations build a validator");
    let decls = validator.declarations();
    for kind in ["smtp", "matrix"] {
        let iris = decls
            .connector_iris(kind)
            .unwrap_or_else(|| panic!("{kind} not declared"));
        assert!(iris.class_iri.ends_with(&format!(
            "/{kind}#{}",
            if kind == "smtp" {
                "SmtpConnector"
            } else {
                "MatrixConnector"
            }
        )));
    }
    let cg = ConfigGraph::with_validator(&store, decls, &validator);

    cg.set_smtp_connector("acme", &smtp("bot@example.com"))
        .unwrap();
    let got = cg
        .get_smtp_connector("acme", "main")
        .unwrap()
        .expect("smtp instance");
    assert_eq!(
        (got.host.as_str(), got.port, got.tls),
        ("smtp.example.com", 587, SmtpTlsMode::Starttls)
    );
    assert_eq!(got.password.as_deref(), Some("s3cret"));

    cg.set_matrix_connector("acme", &matrix("https://matrix.example.com"))
        .unwrap();
    let got = cg
        .get_matrix_connector("acme", "main")
        .unwrap()
        .expect("matrix instance");
    assert_eq!(got.homeserver_url, "https://matrix.example.com");
    assert_eq!(got.access_token, "syt_token");
}

#[test]
fn the_validator_refuses_instances_that_break_the_declarations() {
    let (_dir, store) = setup();
    let validator = ConnectorValidator::new(&declarations::all(), &all_connector_kinds()).unwrap();
    let cg = ConfigGraph::with_validator(&store, validator.declarations(), &validator);

    let err = cg
        .set_smtp_connector("acme", &smtp("not-an-address"))
        .unwrap_err();
    assert!(
        matches!(err, ConfigGraphError::ConnectorValidation(_)),
        "{err:?}"
    );
    assert!(err.to_string().contains("fromAddress"), "{err}");
    let err = cg
        .set_matrix_connector("acme", &matrix("ftp://matrix.example.com"))
        .unwrap_err();
    assert!(
        matches!(err, ConfigGraphError::ConnectorValidation(_)),
        "{err:?}"
    );
    assert!(err.to_string().contains("homeserverUrl"), "{err}");
    assert!(cg.get_smtp_connector("acme", "main").unwrap().is_none());
    assert!(cg.get_matrix_connector("acme", "main").unwrap().is_none());
}
