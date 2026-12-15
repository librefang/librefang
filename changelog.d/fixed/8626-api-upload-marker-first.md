Dashboard and API uploads of a text file or PDF now put the `[File: …] saved to …` marker before the inlined body, as channel attachments already do.
  Behind a body of up to 200K characters the on-disk path sat where a model stops reading, so agents worked from the truncated inline copy instead of the file. (#8858) (@houko)
