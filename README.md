# Feno plugin catalog

Run `cargo test --locked`, `cargo run --locked -p catalog-builder -- validate`, and `cargo run --locked -p catalog-builder -- build` from the repository root. The checked-in `dist/index.json` is sorted by ID and flattens `[plugin]` into each entry. The publisher sets `CATALOG_GENERATED_AT` from the source commit timestamp. Local rebuilds preserve the checked-in timestamp, falling back to the Unix epoch without an existing index.

`distribution.pending_first_release = true` means the listing is for discovery only. A version alone does not make it installable. First-party releases submit both architecture-specific SHA-256 pins and [measured schemas](schemas/tools/FORMAT.md) via the reusable release workflow. Review the preset against the implementation: only named read-only tools may be autonomous, and mutations require approval or denial. Reserved `feno_chat.*` tools are called by the orchestrator and excluded from model context costs. Third-party candidates require independent vetting and digest-pinned artifacts before activation.

### Homelab connectors (pending first release)

Home Assistant, Grafana, Proxmox, storage and Tailscale are native-only discovery listings. Their advertised tools, events and policies follow the handoffs; audit the actual release schemas and safety guards before activation. Grafana replaces the former third-party candidate under the same ID: existing configurations and credentials must be reviewed.

- **homeassistant:** set `HA_URL` and `HA_TOKEN`. Optional: `HA_ALLOW_DOMAINS`, `HA_ALLOW_SENSITIVE_ENTITIES`, `HA_CA_CERT_PATH`. Sensitive physical-security entities remain blocked unless explicitly opted in; service calls, automation changes and notifications require approval. Automations, scenes and scripts can themselves act beyond direct target restrictions; treat their configuration as trusted.
- **grafana:** set `GRAFANA_URL` and `GRAFANA_TOKEN`; optional `GRAFANA_ORG_ID` and `GRAFANA_CURSOR_KEY`. Configure `GRAFANA_WEBHOOK_BIND` and `GRAFANA_WEBHOOK_SECRET` together to enable webhooks. Use a Viewer token for reads; alert writes need additional privileges and approval.
- **proxmox:** set `PROXMOX_URL` and `PROXMOX_API_TOKEN`; optional `PROXMOX_CA_CERT_PATH`, `PROXMOX_TLS_SHA256_FINGERPRINT`, `PROXMOX_PROTECTED_VMIDS`, `PROXMOX_SELF_VMID`, and `PROXMOX_CURSOR_KEY`. PBS uses paired `PBS_URL`/`PBS_API_TOKEN`, with optional `PBS_NODE`, `PBS_CA_CERT_PATH` and `PBS_TLS_SHA256_FINGERPRINT` (independent of PVE trust). Protect critical guests explicitly and set the self VMID when identity detection is ambiguous; snapshots and power changes require approval.
- **storage:** `STORAGE_BACKEND` selects `auto`, `local`, `truenas`, or `both`. TrueNAS needs `TRUENAS_URL` and `TRUENAS_API_KEY`; optional `TRUENAS_API_MODE` selects `rest` (default) or `jsonrpc`, and `TRUENAS_CA_CERT_PATH` and `TRUENAS_TLS_SHA256_FINGERPRINT` configure TLS trust. Local mode needs appropriate ZFS/SMART commands and permissions; `PATH` and `STORAGE_SMART_STATE_DIR` are optional host-controlled inputs. `STORAGE_CURSOR_KEY` is optional. Only `STORAGE_ALLOW_WRITES=true` enables snapshot/scrub operations, which also require approval; leave it unset for read-only operation.
- **tailscale:** `TAILSCALE_DIALECT` selects `tailscale` (default) or `headscale`. For Tailscale set `TAILSCALE_API_KEY` **or** both `TAILSCALE_OAUTH_CLIENT_ID` and `TAILSCALE_OAUTH_CLIENT_SECRET`; `TAILSCALE_TAILNET` defaults to `-`. Headscale uses `HEADSCALE_URL` and `HEADSCALE_API_KEY`, optionally `HEADSCALE_CA_CERT_PATH`, `HEADSCALE_DNS_SNAPSHOT` and `HEADSCALE_PREAUTH_USER` (needed for pre-auth key expiry on Headscale 0.23–0.27). `TAILSCALE_LOCAL_SOCKET` and `TAILSCALE_CURSOR_KEY` are optional. `TAILSCALE_ALLOW_MUTATIONS=true` enables device and key changes; these also require approval.

Optional variables, including backend-specific secrets, are passed through only when configured on the host; they are not all required simultaneously. Protect daemon environment secrets. Handoff schema budgets are 900, 920, 920, 820 and 780 tokens respectively, enforced on measured snapshots as well as declared metrics.

For Grafana, Proxmox, storage and Tailscale, configure the respective cursor key as a stable, random secret of at least 32 bytes to resume signed event cursors across restarts; otherwise cursors expire on restart. Approval is enforced by the trusted `fenod` caller and is separate from connector-side write gates and upstream permissions.

The schema checks structure; the builder also checks directory/ID consistency, unique IDs, official namespace and budget, pins, runtime isolation warnings, and release completeness. The publisher regenerates the index, commits changes, and sends `catalog-updated` to `fenocroft/fenocroft.github.io` using the `FENOCROFT_PAGES_DISPATCH_TOKEN` repository secret, which needs dispatch access to that repository.

## Native and container delivery

Discord, Slack, Telegram, WhatsApp (WAHA), Matrix, ntfy, GitHub, Forgejo, GitLab, Linear and Sentry support both native execution and a non-root Linux container. `systemd` and `containers` are native-only because their tools inspect host services or a container engine socket. No connector needs access to a Croft sandbox.

### Build a connector now

For a pending listing, clone its repository and build locally. For example:

```sh
git clone https://github.com/fenocroft/feno-mcp-github.git
cd feno-mcp-github
podman build -t localhost/feno-mcp-github:local .
podman run --rm --network=none localhost/feno-mcp-github:local --tools-json
```

Docker works with the same Dockerfile. For an MCP client, run the image with `-i`, without `-t` or a published port. In `fenod.toml` the local image can be used as follows:

```toml
[mcp_plugins.github]
transport = "stdio"
command = "podman"
args = ["run", "--rm", "-i", "--pull=never", "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges", "--http-proxy=false", "--env=GITHUB_TOKEN", "localhost/feno-mcp-github:local"]
env_passthrough = ["PATH", "HOME", "XDG_RUNTIME_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME"]
env_from_host = { GITHUB_TOKEN = "FENO_GITHUB_TOKEN" }
```

Build the image as the daemon user. Set `FENO_GITHUB_TOKEN` for the daemon, attach `github` to the agent with its normal approval policy, and restart `fenod`. Only explicitly forwarded variables enter the container. Use endpoints reachable from its network; `localhost` refers to the connector itself.

### Install a published release

The [v0.1.0 GitHub release](https://github.com/fenocroft/feno-mcp-github/releases/tag/v0.1.0) also provides OCI archives for use without GHCR access. In an empty directory on Linux, download the archive for your architecture, verify its checksum and load it:

```sh
file="feno-mcp-github-v0.1.0-$(uname -m).oci.tar"
gh release download v0.1.0 -R fenocroft/feno-mcp-github -p "$file" -p SHA256SUMS
awk -v file="$file" '$2 == file' SHA256SUMS | sha256sum -c - &&
  podman load -i "$file"
```

Use the printed image ID in place of `localhost/feno-mcp-github:local` above. This is a local configuration, independent of the registry-based installer.

The CLI container installer needs access to the pinned image on GHCR. If the package is private, authenticate with `podman login ghcr.io` as a user with package access, or use the archive above. Choose one installation:

```sh
# Rootless Podman
feno plugin install github --method container
feno plugin enable github --agent core-maintainer --method container

# Or a native executable
feno plugin install github --method binary
feno plugin enable github --agent core-maintainer --method binary
```

The same plugin ID, MCP schemas and policy apply in both modes. A plugin definition is shared by attached agents. Native-only clients can continue using `kind = "native_binary"` and the archive pins. `oci_repository` advertises the additional build option, not a pull target. The release workflow records `oci_image` as `ghcr.io/fenocroft/feno-mcp-<id>@sha256:<index-digest>` to select the correct Linux amd64 or arm64 image. Make the GHCR package public before merging the first catalog PR for public use.
