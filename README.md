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

The storage is [contreforts-oxdb](https://github.com/contreforts-ai/contreforts-oxdb), which the
workspace that builds this crate must name:

```toml
[workspace.dependencies]
contreforts-oxdb = { git = "https://github.com/contreforts-ai/contreforts-oxdb", rev = "b6dc55ea" }
```

It needs Rust 1.89, and no C++ toolchain. A program that lets others write to its stores should also
enable the feature `keyed-hash` of contreforts-oxdb. The stores it writes then can't be opened without
that feature.

## Storage

The datadir holds the store in `store/`. One process at a time can open it; a second one is
refused. A record is saved as a whole or not at all, and is on disk when the call returns.

If writing to disk fails (a full disk, say), the call returns an error and readers don't see the
change, but it can be there after a restart. Restart once the disk is fixed, and check.

The writing methods of one store take turns. Writes through `ConfigStore::inner()` do not.

- `ConfigStore::backup(path)` copies what the store holds, while it is in use, to a new datadir.
- `ConfigStore::export_turtle(output)` writes the configuration graph as Turtle.

### Secrets

`ConfigStore::open` stores secrets in clear: protect the datadir, its backups and its exports as you
would the secrets.

`ConfigStore::open_with_secrets(path, key_file, declarations)` encrypts them, in `<datadir>/secrets`.
The graph then only says where each one is, and so do SPARQL queries and exports; the connectors'
getters return the secrets as before.

- **The key** is a file of exactly 32 random bytes, which only the program can read:

  ```sh
  (umask 077; head -c 32 /dev/urandom > config-store.key)
  ```

  Keep a copy of it, away from the datadir and its backups. Without it the secrets are lost, and
  with it anyone who has the datadir can read them.
- **`declarations`** is the connectors' SHACL Turtle. The fields it marks `contreforts:secret true`
  are encrypted; one that it doesn't mark is stored in clear. For a kind without a declaration,
  those of the kinds this crate knows are. A connector whose declaration is not in this Turtle is
  refused.
- **Turning it on** encrypts, at the first start, the secrets that the store holds in clear, or that
  it imports from Turtle files. Turtle files, backups and exports of before still hold them: delete
  those. There is no turning it off, nor going back to an earlier version of this crate: `open`
  refuses the datadir.
- **`store` and `secrets` belong together.** A start with two that don't match is refused if a
  secret is missing, and deletes the secrets that `store` doesn't use otherwise.
- Writes through `ConfigStore::inner()` are not encrypted until the next start.

Encrypted or not, a backup holds only the current secrets. A replaced or removed one leaves the files
of the live store within one day, or at the next start if the program is stopped meanwhile. This
deletes files; it does not overwrite the disk blocks they used. Older backups and Turtle files of an
earlier version keep what they held.

### Coming from an earlier version

- **A store on oxnative** (before 2026-12-28): refused. Convert it once with the program stopped,
  using the tool of contreforts-oxdb, then use the new datadir. The old one is left as it is:

  ```sh
  contreforts-oxdb-convert config <datadir> <new datadir> --key <key file>
  ```

  Without encrypted secrets, leave `--key` out.
- **Turtle files** (`config_graph.ttl`, `ontologies/`): the first start imports them, from their
  newest readable backup if they are damaged. They are left as they are and never read again. Going
  back to the earlier version finds the configuration as it was that day; delete them once you no
  longer need that, as they hold the secrets too.
- **A RocksDB store**: refused until a configuration is read from the Turtle files, with the
  command that exports it. Export to a temporary name, then rename to `config_graph.ttl`. That
  command leaves out imported ontologies: dump each one's graph to `ontologies/<label>.ttl` before
  renaming.
