`POST /api/schedules` now refuses `peer_id` on a workflow schedule with a 400 instead of storing it, and `cron_create` no longer stamps the chat sender onto a workflow job.
  Only an agent-turn fire runs as the job's `peer_id`; a workflow fire runs its steps with no sender, so the field looked like it decided who owned the memory those steps wrote while every row still landed unowned.
  Existing workflow schedules that already carry the field keep loading and firing, with a warning at boot. (#8875) (@houko)
