`file_read` now says what can read a file instead of dead-ending on it.
For non-UTF-8 content the error names the format and size, states that this tool reads text only, and points at a reader that handles the format — `mcp_office_tools_pdf_read` for PDFs, `document_read` / `xlsx_read` for office documents, `image_analyze` / `media_describe` for images, `speech_to_text` / `media_transcribe` for audio and video.
The old message was `Invalid parameter 'path': File '…' contains non-UTF-8 content: …`, which reads as "this path is unreadable": an agent retried the same call or told the user it had no access, while an MCP document reader was opening the same file.
Nothing is decoded lossily, because a PDF or a DOCX is a container and replacement characters in front of the model are worse than a refusal.
An unknown extension is reported as binary, with no tool named. (#8805) (@nevgenov)
