# Plugin signing — trust model

LibreFang plugins are third-party code that runs inside the daemon process.
Anything an attacker can drop into `~/.librefang/plugins/` is one
`PluginManifest`-scoped RCE away from the user. The signing pipeline is the
defense-in-depth layer that protects the **distribution channel** —
download-time tampering, compromised registry frontends, MITM on the install
path.

For the operator-side runbook (keygen, deploy, rotation), see
`web/workers/SIGNING.md`.

## Installing from the official plugin registry

The default registry is `librefang/librefang-registry`. The installer reads the
plugin files from GitHub and checks the plugin name against the signed plugin
index. The official index and its detached signature are published together.

- `https://raw.githubusercontent.com/librefang/librefang-registry/main/plugins-index.json`
- `https://raw.githubusercontent.com/librefang/librefang-registry/main/plugins-index.json.sig`

The default verification path requires a verified index containing the plugin.
A manifest checksum alone cannot satisfy this requirement. If the remote index
is unavailable, the daemon can use a cached index after verifying its signature
again. A missing or invalid cache leaves the install blocked.

Self-hosted registries retain their `index.json` and `index.json.sig` paths.
`LIBREFANG_REGISTRY_INDEX_URL` and `LIBREFANG_REGISTRY_INDEX_SIG_URL` override
the two URLs independently. Changing the URLs leaves key selection unchanged.

## The pubkey resolver chain

`resolve_registry_pubkey()` walks three sources in order. The first valid
key wins; subsequent calls in the same process re-walk the chain, so an
operator can override mid-session via env vars without restarting the
daemon.

### 1. `LIBREFANG_REGISTRY_PUBKEY` env var

Highest priority. Useful for self-hosted registries, CI smoke tests, and
operators who want the key embedded in their config-management layer
rather than fetched at runtime. Must be a base64-encoded raw 32-byte
Ed25519 public key — the same shape `ed25519_dalek::VerifyingKey::from_bytes`
consumes.

### 2. Embedded registry key

The official client ships the active key in `EMBEDDED_REGISTRY_PUBKEYS`.
It can verify the official index without contacting a public-key server.
The verifier also checks unexpired prior keys during a rotation window.

### 3. Cached or remote public key

If the configured and embedded keys are unavailable, the resolver checks
`~/.librefang/registry.pub` before attempting an HTTP fetch. The fallback URL
can be configured with `LIBREFANG_REGISTRY_PUBKEY_URL`.

Network failures (timeout, non-2xx, malformed body) propagate as `Err` from
the resolver. The caller decides whether to hard-fail (index verification)
or fall through to SHA-256-only (archive install).

## What gets signed

| Artefact | Signed by | Canonical bytes |
|---|---|---|
| Registry index | Official registry | The exact bytes of `plugins-index.json`. The daemon reads the detached signature from `plugins-index.json.sig`. |
| Marketplace bundle metadata | `marketplace-worker` on `POST /v1/packages/<slug>/versions` | `<slug>@<version>\|<bundle_url>\|<bundle_sha256>` (UTF-8). The daemon reconstructs this string locally before verifying. |

The bundle bytes themselves are NOT signed — only the metadata. The
SHA-256 of the bundle bytes is in the metadata, so a tampered bundle
fails the SHA-256 check. This split lets the bundle live on any CDN
(GitHub Releases, R2, S3) without requiring the worker to pipe gigabytes
through itself.

## Why Ed25519 (and not RSA / ECDSA)

- 32-byte public keys, 64-byte signatures — easy to ship as base64 in env
  vars, HTTP headers, and TOFU files.
- Deterministic signatures (no nonce reuse foot-guns).
- Native to Web Crypto in Cloudflare Workers (since 2023) and to
  `ed25519_dalek` in Rust.
- No curve-vs-key-size choices to misconfigure.

## What this is NOT

- **Not a replacement for code review.** A signed plugin from a trusted
  registry can still be malicious. The signature only attests "this came
  from the holder of the private key", not "this code is safe".
- **Not transparency log.** There is no Merkle tree, no Sigstore-style
  rekor. Rotation history, signing audit trails, and revocation are
  manual processes documented in `web/workers/SIGNING.md`.
- **Not key escrow.** The private key lives only as a Cloudflare Worker
  secret. Loss of that secret means all future signatures need a fresh
  keypair and a coordinated daemon-side rotation.

## References

- `crates/librefang-runtime/src/plugin_manager/registry.rs` — `resolve_registry_pubkey`,
  `verify_registry_index` and `fetch_verified_index`
- `crates/librefang-runtime/src/plugin_manager/install.rs` — `install_from_registry`
- `web/workers/registry-worker/index.js` — `signWithRegistryKey`,
  `handleSignedIndex`, `handleSignedIndexSig`, `handlePubkey`
- `web/workers/marketplace-worker/index.js` — `signWithRegistryKey`,
  `handleVersionSignature`, `handlePubkey`
- `web/workers/keygen.mjs` — Ed25519 keypair generation
- `web/workers/SIGNING.md` — operator runbook
