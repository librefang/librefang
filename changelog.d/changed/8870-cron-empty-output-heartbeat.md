Stop sending a `(cron heartbeat: empty output)` marker to conversational targets when a job produced no output.
A run with nothing to say now publishes nothing to any chat and records nothing there, and its `local_file` targets are skipped too, because an empty body would truncate the last report.
A `webhook` entry of `delivery_targets` still fires with an empty `output`, since its question is "did the job run" — that is the liveness signal the marker used to carry; the legacy `[delivery]` wing keeps returning early, webhook included.
An empty fire that suppresses something is logged once for both wings, and that log line is the only trace of it — the fire still counts as a success, so the run history looks like a run that delivered (#8870) (@nevgenov)
