Add an `ask` MCP taint policy action that routes a would-be blocked outbound call to the human approval queue instead of refusing it.
The approval is bound to the SHA-256 of the exact arguments and consumed by the single resumed call, so it authorizes that one call only and re-prompts if the arguments change.
The request, audit row and notification carry a tool name, rule id, a length-only value redaction and the arguments hash; the displayed JSON path keeps plain field names (including known credential key names such as `api-key`) and masks any credential-looking or non-identifier key segment as `••••`.
Deny and timeout keep the taint violation text and add `TAINT_APPROVAL_DENIED` / `TAINT_APPROVAL_TIMEOUT` (#8816) (@nevgenov)
