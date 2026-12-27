Send `X-Pplx-Integration: librefang` on requests to `api.perplexity.ai`, from both the LLM driver and Perplexity web search, so that Perplexity can attribute the traffic to LibreFang.
  Other hosts never receive the header, and a value set through `extra_headers` takes precedence (#8945) (@qirh)
