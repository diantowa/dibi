# Connections

How a connection is described, what each setting does, and how each was verified. The settings follow
TablePlus's connection form; everything listed here does something. Where it does not yet, it says so.

## The screens

- **Launcher** (before a connection is open): saved connections, grouped, with a search box. Double-click or Enter connects.
  Right-click a connection: Connect, Edit, Duplicate, Move to group, Delete. Right-click a group: Rename, Delete (keeps its connections).
- **Database picker** (`+ New connection`, Ctrl+N): search, a tile per driver, and the buttons **Cancel · Import Connection · New Group · Create**.
- **Connection form**: General, Connection, Over SSH, Other options, with **Save & Connect · Save · Test · Cancel · Delete**.
- **Import / Export**: paste connection URLs or give a file; export writes every connection and group to a file.

## Settings

| Setting | What it does | Verified by |
|---|---|---|
| Name | Shown in the list and the top bar. Empty becomes `user@host:port`; a taken name gets ` 2`, ` 3`, ... | unit tests (`config`, `connections`) |
| Status color | Six colours. Drawn as a bar on the list row and as the fill of the top bar while connected, so production does not look like a test database. | GUI run |
| Tag | Free text such as `prod`. Shown next to the name; searchable. | GUI run |
| Group | Pick an existing group or type a new one. Groups are collapsible, empty groups are kept, search matches a group's name too. | unit tests, GUI run |
| Safe mode | **Silent**: send everything. **Confirm**: a dialog shows the exact SQL before any change runs (editor statements and staged table edits). **Read-only**: refuses anything that is not a plain read, turns editing off in the grid, and on PostgreSQL also sets `default_transaction_read_only` for the session so the server refuses too. CrateDB has no such setting, so there the app is the only guard. | integration test (PostgreSQL), GUI run (confirm, read-only on CrateDB) |
| Host, Port, User, Database | For CrateDB the database is the default schema (`doc`). | integration tests |
| Password | Typed per session, or saved with the **Save password** checkbox (form, and the prompt that opens when a server asks). Saved passwords are in `vault.bin`, never in `connections.conf` or an export; they follow a rename and a duplicate and go with a delete. If a server needs a password that was not typed or saved, the first attempt fails and a prompt asks for it; servers that trust the client never ask. | unit tests (`vault.rs`, `connections.rs`), GUI run (prompt appeared only after the server refused) |
| SSL mode | `DISABLE`, `PREFER` (default), `REQUIRE` (encrypted, certificate not checked), `VERIFY FULL` (chain and host name checked against the built-in public roots plus an optional CA file). | integration tests against a TLS PostgreSQL: each mode, self-signed refused, CA accepted, wrong host refused, cancel over TLS |
| CA certificate | PEM file of extra trusted roots for `VERIFY FULL`. | integration test |
| Over SSH | Starts the system `ssh -N -L` to a jump host and connects through the local port. Key or agent authentication only (it runs without a terminal and cannot ask for a password). The tunnel ends when the connection does. | integration tests against a real sshd: queries through the tunnel, port closes with the tunnel, wrong key and dead host give ssh's own message; GUI run |
| Timeout | Seconds to wait when connecting (1 to 600). | unit test |
| Bootstrap SQL | One statement per line, run after connecting (`SET search_path TO app`). A failing statement stops the connection and names the statement. | integration test |
| Test | Connects with the form's current values, reads the server version, says whether TLS was really used and whether SSH was used, and closes. | integration test, GUI run |

The top bar of an open connection shows its name, tag, `TLS` or `not encrypted` (`no TLS` inside an SSH tunnel), `SSH tunnel`,
the safe mode and the server version. `TLS` means the server took the upgrade: in `PREFER` mode against a server without TLS it
says `not encrypted` (this was a bug found while testing: the first version only checked that a TLS connector existed).

## Import

One connection per line:

```
postgresql://user:pass@host:5432/db?sslmode=require
cratedb://crate@host:5432/doc
jdbc:postgresql://host:5432/db?user=u&password=p        (as DBeaver shows it)
jdbc:crate://host:5432/
```

`sslmode`, `sslrootcert`, `connect_timeout`, `user` and `password` are read; `%40`-style escapes and `[::1]` hosts work.
A file may hold such lines or a DiBi connections file (the format below). Lines that cannot be read are listed, not dropped silently.
A password found in a URL is used for that connection's next connect and is not saved.

Not imported yet: DBeaver's `data-sources.json` and TablePlus's export bundle.

## File format

`~/.config/dibi/connections.conf` (`$XDG_CONFIG_HOME`, `%APPDATA%` on Windows), mode 0600, written through a temp file and a rename.
Values are one line; a newline in a value is flattened so it cannot start a new section.

```
[group:Production]                 groups, including empty ones

[local crate]
driver = cratedb                   postgres | cratedb
host = localhost
port = 5433
user = crate
database = doc
group = Production
tag = analytics
color = green                      none | green | gray | blue | orange | red
safe_mode = confirm                silent | confirm | readonly
ssl = prefer                       disable | prefer | require | verify-full
ca_file = /path/ca.pem
ssh_host = bastion.example.com
ssh_port = 22
ssh_user = me
ssh_key = /home/me/.ssh/id_ed25519
timeout = 10
bootstrap = SET search_path TO app   repeated, one line per statement
```

## Test environment

```bash
# PostgreSQL with TLS and a password, on 5435 (certificates: a CA that signs a localhost/127.0.0.1 server certificate)
docker run -d --name pgtls --network host -v /tmp/pgtls:/certs:ro -e POSTGRES_PASSWORD=dibi -e POSTGRES_DB=dibi -e PGPORT=5435 \
  postgres:16 -c ssl=on -c ssl_cert_file=/certs/server.crt -c ssl_key_file=/certs/server.key
# the stock image trusts 127.0.0.1; remove those lines to make it ask for a password
docker exec pgtls bash -c "sed -i '/trust/d' /var/lib/postgresql/data/pg_hba.conf"; docker exec -u postgres pgtls pg_ctl reload -D /var/lib/postgresql/data
# sshd for the tunnel tests: 127.0.0.1:2222, key /tmp/sshtest/id_test, then run with DIBI_SSH_TEST=1
```

A certificate that is also a CA (`openssl req -x509` on its own) is refused by `VERIFY FULL` as an end-entity certificate, which is
correct; the test certificates are a CA plus a server certificate it signed.

## Not done

- **Password storage**: an encrypted file, `vault.bin` (AES-256-GCM, `ring`, no new dependency), with a random per-installation key in `vault.key` (both mode 0600, next to `connections.conf`). Same protection level as DBeaver (readable by whoever can read both files as this user) but a copied `vault.bin` alone is useless. The macOS keychain was rejected: it asks for the login password again on every unsigned build. Still open: an optional master password, and the OS keyring as a second `PasswordStore`.
- `VERIFY CA` (chain without host name) is read as `VERIFY FULL`. `VERIFY FULL` cannot be combined with SSH, because the host name is then `127.0.0.1`; the form says so.
- SSH password authentication, and a tunnel that survives the app being killed (the `ssh` child is killed when the connection ends, not when the process is killed).
- Client certificates for TLS (SSL keys), SSH agent forwarding, proxies.
- Drivers other than PostgreSQL and CrateDB: the picker lists what exists, nothing greyed out for what does not.
- Drag and drop to move a connection between groups (use the right-click menu or the form), reordering, and remembering which groups are collapsed across restarts.
