# contreforts-config

Gives configuration its own Oxigraph runtime and datadir, separate from
`contreforts-kg`'s knowledge-graph store, so that wiping or re-syncing a
knowledge-graph instance can never touch hand-entered configuration.
It implements the store-separation design decided in
contreforts/contreforts-workspace#18: its own store, its own path, its own
lifecycle, with no dependency on `contreforts-kg`.

## Declarations

This crate declares no connector kinds. Connector crates and hosts ship their SHACL
declarations and pass them to `ConnectorValidator::new`. The `smtp` and `matrix` declarations
live in `contreforts-connector-mail` and contreforts-deepthought-bot (#25).

A connector belongs to a company, or to the installation (`Scope::Installation`): a setting of
the host itself, which needs no company. The methods that take a declared kind accept both.

## Building

The storage is [oxnative](https://github.com/ds-labs-org/oxnative), which only the contreforts-ai
fork of Oxigraph has. Cargo reads patches from the root of the workspace, so the workspace that
builds this crate must have, all at the same revision:

```toml
[patch.crates-io]
oxigraph = { git = "https://github.com/contreforts-ai/oxigraph", rev = "232087d6" }
oxrdf = { git = "https://github.com/contreforts-ai/oxigraph", rev = "232087d6" }
oxttl = { git = "https://github.com/contreforts-ai/oxigraph", rev = "232087d6" }
spargebra = { git = "https://github.com/contreforts-ai/oxigraph", rev = "232087d6" }
```

It needs Rust 1.90, and no C++ toolchain.

## Storage

The datadir holds the store in `store/`. One process at a time can open it; a second one is
refused. A record is saved as a whole or not at all, and is on disk when the call returns.

If writing to disk fails (a full disk, say), the call returns an error, but that does not say that
nothing changed: the change can be visible until the program stops and be gone after that, or
appear only after a restart. Restart once the disk is fixed, and check.

The writing methods of one store take turns. Writes through `ConfigStore::inner()` do not.

- `ConfigStore::backup(path)` copies what the store holds, while it is in use, to a new datadir.
- `ConfigStore::export_turtle(output)` writes the configuration graph as Turtle.

### Secrets

Secrets are stored in clear: protect the datadir, its backups and its exports as you would the
secrets. A backup and an export hold only the current ones. The files of the live store can keep a
replaced or removed secret for as long as the store lives. To get rid of them:

1. stop whatever writes to the configuration;
2. have the program call `ConfigStore::backup("<backup>")`;
3. stop the program;
4. delete the directory `<datadir>/store` and move `<backup>/store` to `<datadir>/store`;
5. start the program.

This deletes the old files; it does not overwrite the disk blocks they used. Older backups and
Turtle files of an earlier version keep what they held.

### Coming from an earlier version

- **Turtle files** (`config_graph.ttl`, `ontologies/`): the first start imports them, from their
  newest readable backup if they are damaged. They are left as they are and never read again. Going
  back to the earlier version finds the configuration as it was that day; delete them once you no
  longer need that, as they hold the secrets too.
- **A RocksDB store**: refused until a configuration is read from the Turtle files, with the
  command that exports it. Export to a temporary name, then rename to `config_graph.ttl`. That
  command leaves out imported ontologies: dump each one's graph to `ontologies/<label>.ttl` before
  renaming.
