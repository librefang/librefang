Add TrustedRouter as a built-in OpenAI-compatible provider: set `TRUSTEDROUTER_API_KEY` and use `provider = "trustedrouter"`.
  Requests to `api.trustedrouter.com` carry `X-Title: LibreFang`; other hosts never receive that header, and a value set through `extra_headers` takes precedence (@jperla)
