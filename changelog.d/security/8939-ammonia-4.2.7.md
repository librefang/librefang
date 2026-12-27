Raised the locked ammonia from 4.2.6 to 4.2.7, which closes RUSTSEC-2026-0716: incorrect namespace handling on the `set` tag lets crafted markup through the HTML sanitiser.
  It is reached only through SurrealDB in the opt-in `librefang-storage` crate, so the default SQLite build never linked the affected code, but the advisory failed the audit on every pull request (#8939) (@houko)
