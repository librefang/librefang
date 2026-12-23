Publish `@librefang/sdk`, `@librefang/cli` and the eight `@librefang/cli-*` platform packages to npm through trusted publishing (OIDC) instead of a stored token.
  npm rejected the token during the v2026.12.18 release, which left the SDK and CLI packages on 2026.11.11.
  `@librefang/cli` now also pins its platform packages to the version being released: the pins were published as `0.0.0`, which does not exist, so `npm install -g @librefang/cli` installed a launcher without a binary (#8933) (@houko)
