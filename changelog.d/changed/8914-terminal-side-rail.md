- The chat page can keep a terminal beside the conversation, so a run and the shell it is working in stay on screen together.
  The side rail mounts the same panel as the `/terminal` page rather than a copy of it: one component now serves both surfaces, so the WebSocket lifecycle, the tmux window tabs, reconnect rules and the root warning cannot drift apart between them.
  Embedded mode drops only the page chrome — no page header, no fullscreen control, and no redirect to the overview when the host has the terminal disabled, which would otherwise throw the user out of the conversation they are in.
  The rail is desktop-only like the agent sidebar, is hidden until opened from the chat header, and the choice is remembered per browser. (#8914) (@DaBlitzStein)
