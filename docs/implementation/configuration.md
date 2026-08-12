# Configuration contract

`config/example.toml` is strict and credential-free. Unknown fields, wrong types,
and unsupported schema versions fail with the TOML location or a stable dotted
field name.

## Fields

| Field | Constraint |
|---|---|
| `schema_version` | exactly `1` |
| `runtime.channel_capacity` | integer from 1 through 4096 |
| `capture.max_payload_bytes` | integer from 1 through the 16 MiB format limit |
| `capture.data_directory.kind` | `platform_data` or `absolute` |
| `capture.data_directory.relative` | non-empty relative path without parent/root components |
| `capture.data_directory.path` | absolute path when `kind = "absolute"` |
| `provider.enabled` | exactly `false` in this milestone |

The platform strategy resolves through `LOCALAPPDATA` on Windows,
`~/Library/Application Support` on macOS, and `XDG_DATA_HOME` or `~/.local/share`
on other Unix systems. Resolved capture paths inside the nearest Git worktree are
rejected. The same check applies to `eewctl` command-line overrides.

No provider endpoint or credential is accepted. When a later authorized adapter
needs secrets, values must come from environment variables or a dedicated secret
source, never committed TOML.

## Validation

```text
cargo run -p eewctl -- config validate
cargo run -p eewctl -- config validate --json
```

Configuration validity means only that local groundwork invariants are satisfied.
It does not establish provider access, scientific validity, security review, or
warning capability.
