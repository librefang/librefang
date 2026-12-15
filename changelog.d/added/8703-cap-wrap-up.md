A turn that spends its whole iteration budget on tool calls now ends with a short status report from the model (what it did, what is left, what failed) followed by the cut-off notice, instead of the notice alone.
  The cap exit runs after the model's last call, so no prompt rule could produce that reply; the loop now makes exactly one tools-disabled completion for it. (#8861) (@houko)
