Leave saved memory unchanged when the user asks for that, or asks only to see what would be saved.
  The background memory step runs after the reply and never saw the instruction as one, so it stored facts from a turn whose reply said that nothing had been saved.
  Such a turn now stores no extracted facts, no relations and no record of the exchange, and the extractor no longer takes previews and undecided proposals for facts (#8955) (@houko)
