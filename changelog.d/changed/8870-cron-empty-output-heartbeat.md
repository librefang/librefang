Stop sending a `(cron heartbeat: empty output)` marker to every `delivery_targets` entry when a job produced no output.
An empty fire now delivers and records nothing, and leaves one warning in the log plus the job's run history instead.
The marker existed as a liveness signal, but a delivery that is recorded in the chat's history would have read as something the agent actually said; machine liveness belongs on a `webhook` or `local_file` target, and a job that deliberately has nothing to say uses `[SILENT]` (#8870) (@nevgenov)
