A `[schedule.periodic]` or `[schedule.continuous]` loop in `agent.toml` can now name the person its turns run as with `peer_id`, the way a cron job created from a chat runs as its creator.
  Without it the loop's turns run as the agent itself, so everything an autonomous loop memorized was filed under the agent's own id and never came back when its owner talked to it through a channel.
  Leaving `peer_id` out keeps the old behaviour. (#8872) (@houko)
