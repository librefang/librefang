import { TerminalPanel } from "../components/TerminalPanel";

// The terminal lives in `components/TerminalPanel` so the chat can mount the
// same panel in its side rail. This page keeps the route and the full chrome.
export function TerminalPage() {
  return <TerminalPanel />;
}
