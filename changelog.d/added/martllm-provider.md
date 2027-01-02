Add MartLLM as a built-in OpenAI-compatible provider: set `MARTLLM_API_KEY` and use `provider = "martllm"`.
  Requests to `api.martllm.com` carry `X-Title: LibreFang`; other hosts never receive that header, and a value set through `extra_headers` takes precedence (@al-global-tech)
