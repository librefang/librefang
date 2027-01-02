import { slugifyWithCounter } from "@sindresorhus/slugify";

// Each document has its own counters, shared between all its heading levels.
export function createHeadingId() {
	const slugify = slugifyWithCounter();
	const usedIds = new Set();

	return (text) => {
		let id;

		// Config-style headings like [exec_policy] or [[mcp_servers]]:
		// strip brackets and preserve underscores/dots as-is.
		const bracketMatch = text.match(/^\[+([^\]]+)\]+$/);
		if (bracketMatch) {
			id = bracketMatch[1].trim().toLowerCase();
		} else {
			id = slugify(text);
		}

		// @sindresorhus/slugify strips CJK characters, producing empty IDs.
		// Fall back to a Unicode-aware slug that preserves CJK, Kana, Hangul, etc.
		if (!id && text) {
			id = text
				.trim()
				.replace(/\s+/g, "-")
				.replace(/[^\p{L}\p{N}-]/gu, "")
				.replace(/-{2,}/g, "-")
				.replace(/^-|-$/g, "");
		}

		// Deduplicate IDs that the counter didn't handle
		if (usedIds.has(id)) {
			let counter = 2;
			while (usedIds.has(`${id}-${counter}`)) {
				counter++;
			}
			id = `${id}-${counter}`;
		}
		usedIds.add(id);

		return id;
	};
}
