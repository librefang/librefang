A `channel_send` delivery with no text of its own now records a descriptor — `[image]`, `[file: <name>]`, `[poll] <question>` — instead of the raw URL.
The mirror body is what the model reads back later as "what I sent to this chat", so an uncaptioned image was putting a bare link into the transcript: noise for the reader, and a chat platform's own file URL can embed the bot token (#8705).
The caption still wins when there is one, because that is what the human actually read. (#8867) (@nevgenov)
