import type { ContactSuggestionDto } from '@tagmail/api-types';
import {
	SUGGEST_DELAY_MS,
	SUGGEST_LIMIT,
	chosen,
	step,
	suggestQuery,
	withoutTaken
} from './suggest';

export type SuggestFetch = (
	q: string,
	limit: number,
	signal: AbortSignal
) => Promise<ContactSuggestionDto[]>;

let ids = 0;
/** A press longer than this is no tap; the field may commit on blur again. */
const PRESS_MS = 1500;

/**
 * The suggestion list of one combobox: asks after a short pause, drops
 * answers to text that changed since, and keeps the highlighted option.
 */
export class Suggester {
	items = $state.raw<ContactSuggestionDto[]>([]);
	active = $state(-1);
	readonly listId = `suggest-${++ids}`;

	readonly #fetch: SuggestFetch;
	readonly #taken: () => readonly string[];
	readonly #delay: number;
	#timer: ReturnType<typeof setTimeout> | undefined;
	#pressedAt = 0;
	#ctl: AbortController | null = null;

	constructor(
		fetch: SuggestFetch,
		taken: () => readonly string[] = () => [],
		delay = SUGGEST_DELAY_MS
	) {
		this.#fetch = fetch;
		this.#taken = taken;
		this.#delay = delay;
	}

	get open(): boolean {
		return this.items.length > 0;
	}

	optionId(index: number): string {
		return `${this.listId}-${index}`;
	}

	/** The `aria-activedescendant` of the input. */
	get activeId(): string | undefined {
		return this.open && this.active !== -1 ? this.optionId(this.active) : undefined;
	}

	/** The field's text changed. */
	input(text: string): void {
		this.#cancel();
		const q = suggestQuery(text);
		if (q === null) {
			this.close();
			return;
		}
		const ctl = new AbortController();
		this.#ctl = ctl;
		this.#timer = setTimeout(() => {
			this.#fetch(q, SUGGEST_LIMIT, ctl.signal).then(
				(found) => {
					if (ctl.signal.aborted) return;
					this.items = withoutTaken(found, this.#taken());
					this.active = this.items.length > 0 ? 0 : -1;
				},
				() => {
					// Suggestions are a convenience: offline or failing, the field still takes addresses.
					if (!ctl.signal.aborted) this.close();
				}
			);
		}, this.#delay);
	}

	/** An option is being pressed: the input's blur is part of that tap, not a leave. */
	get pressing(): boolean {
		return Date.now() - this.#pressedAt < PRESS_MS;
	}

	press(): void {
		this.#pressedAt = Date.now();
	}

	release(): void {
		this.#pressedAt = 0;
	}

	move(delta: 1 | -1): void {
		this.active = step(this.active, this.items.length, delta);
	}

	/** What Enter or Tab takes for `text`, if anything. */
	pick(text: string): ContactSuggestionDto | null {
		return this.open ? chosen(text, this.items, this.active) : null;
	}

	close(): void {
		this.#cancel();
		this.items = [];
		this.active = -1;
	}

	#cancel(): void {
		clearTimeout(this.#timer);
		this.#ctl?.abort();
		this.#ctl = null;
	}
}
