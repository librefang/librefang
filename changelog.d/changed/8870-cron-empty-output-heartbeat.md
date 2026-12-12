Stop sending a `(cron heartbeat: empty output)` marker to conversational targets when a job produced no output.
A run with nothing to say now publishes nothing to any chat and records nothing there; the `webhook` and `local_file` targets still fire with an empty `output`, because they answer "did the job run", not "what did it say", and that is the liveness signal the marker used to carry.
The empty fire is logged once for both `[delivery]` and `delivery_targets`, and stays visible in the job's run history (@nevgenov)
