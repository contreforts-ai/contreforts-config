# contreforts-config

Gives configuration its own Oxigraph runtime and datadir, separate from
`contreforts-kg`'s knowledge-graph store, so that wiping or re-syncing a
knowledge-graph instance can never touch hand-entered configuration.
This crate is the target of `contreforts-config`/D2 in
contreforts/contreforts-workspace#58 (phase D of the bootstrap epic,
contreforts/contreforts-workspace#20), and implements the store-separation
design decided in contreforts/contreforts-workspace#18 — its own store, its
own path, its own lifecycle, with no dependency on `contreforts-kg`.

## Declarations for config-only kinds

`smtp` and `matrix` have no connector crate, so their SHACL declarations ship here, in
`declarations/` and as `contreforts_config::declarations::{SMTP_DECLARATION_TTL,
MATRIX_DECLARATION_TTL, all}`. A host appends `declarations::all()` to the shapes it passes to
`ConnectorValidator::new`, next to the product declarations. Once declared, a kind's fields are
read and written in its own namespace (`.../ontologies/smtp#`, `.../ontologies/matrix#`), not
`CORE_NS`.
