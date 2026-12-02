import type { ContactSuggestionDto } from '@tagmail/api-types';
import { isValidEmail } from '../compose/addresses';

/** How many suggestions a recipient or guest field shows. */
export const SUGGEST_LIMIT = 8;
/** Typing pauses this long before the field asks the server. */
export const SUGGEST_DELAY_MS = 120;

/**
 * What to ask suggestions for: the typed text, unless it is empty or
 * already a list (`a, b`) or a full `Name <address>`.
 */
export function suggestQuery(text: string): string | null {
	const q = text.trim();
	if (!q || /[,;<>\n]/.test(q)) return null;
	return q;
}

/** The next active option for an arrow key; wraps around, `-1` for none. */
export function step(active: number, count: number, delta: 1 | -1): number {
	if (count === 0) return -1;
	if (active === -1) return delta === 1 ? 0 : count - 1;
	return (active + delta + count) % count;
}

/**
 * The suggestion Enter or Tab takes. A typed address that no suggestion
 * carries wins over the highlighted one, so a new address goes in as typed.
 */
export function chosen(
	text: string,
	items: readonly ContactSuggestionDto[],
	active: number
): ContactSuggestionDto | null {
	const typed = text.trim().toLowerCase();
	if (isValidEmail(typed)) {
		return items.find((s) => s.email.toLowerCase() === typed) ?? null;
	}
	return items[active] ?? null;
}

/** Leaves out addresses the field holds already, and repeats. */
export function withoutTaken(
	items: readonly ContactSuggestionDto[],
	taken: readonly string[]
): ContactSuggestionDto[] {
	const skip = new Set(taken.map((e) => e.toLowerCase()));
	return items.filter((s) => {
		const key = s.email.toLowerCase();
		if (skip.has(key)) return false;
		skip.add(key);
		return true;
	});
}
