import type { ContactSuggestionDto } from '@tagmail/api-types';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { chosen, step, suggestQuery, withoutTaken } from './suggest';
import { Suggester } from './suggester.svelte';

const ANA: ContactSuggestionDto = {
	name: 'Ana Sousa',
	email: 'ana@sousa.family',
	contactId: 1,
	source: 'contact'
};
const ANDY: ContactSuggestionDto = {
	name: null,
	email: 'andy@mail.example',
	contactId: null,
	source: 'recent'
};

describe('suggestion helpers', () => {
	it('asks only for a single word or address being typed', () => {
		expect(suggestQuery('  an ')).toBe('an');
		expect(suggestQuery('')).toBeNull();
		expect(suggestQuery('a@b.ch, an')).toBeNull();
		expect(suggestQuery('Ana <ana@')).toBeNull();
	});

	it('wraps the highlighted option', () => {
		expect(step(-1, 3, 1)).toBe(0);
		expect(step(-1, 3, -1)).toBe(2);
		expect(step(2, 3, 1)).toBe(0);
		expect(step(0, 3, -1)).toBe(2);
		expect(step(0, 0, 1)).toBe(-1);
	});

	it('keeps a typed address unless a suggestion carries it', () => {
		expect(chosen('an', [ANA, ANDY], 1)).toBe(ANDY);
		expect(chosen('an', [ANA, ANDY], -1)).toBeNull();
		expect(chosen('ANA@sousa.family', [ANDY, ANA], 0)).toBe(ANA);
		expect(chosen('ann@mail.example', [ANA, ANDY], 0)).toBeNull();
	});

	it('leaves out addresses already added', () => {
		expect(withoutTaken([ANA, ANDY], ['Andy@Mail.example'])).toEqual([ANA]);
		expect(withoutTaken([ANA, { ...ANA, source: 'recent' }], [])).toEqual([ANA]);
	});
});

describe('Suggester', () => {
	beforeEach(() => {
		vi.useFakeTimers();
	});
	afterEach(() => {
		vi.useRealTimers();
	});

	it('asks after a pause and highlights the first answer', async () => {
		const fetch = vi.fn(() => Promise.resolve([ANA, ANDY]));
		const s = new Suggester(fetch, () => [], 100);
		s.input('a');
		s.input('an');
		await vi.advanceTimersByTimeAsync(100);
		expect(fetch).toHaveBeenCalledTimes(1);
		expect(fetch.mock.calls[0]).toEqual(['an', 8, expect.any(AbortSignal)]);
		expect(s.open).toBe(true);
		expect(s.activeId).toBe(s.optionId(0));
		s.move(1);
		expect(s.pick('an')).toBe(ANDY);
	});

	it('drops an answer to text that changed meanwhile', async () => {
		let answer: (found: ContactSuggestionDto[]) => void = () => {};
		const s = new Suggester(
			() => new Promise((resolve) => (answer = resolve)),
			() => [],
			0
		);
		s.input('an');
		await vi.advanceTimersByTimeAsync(0);
		s.input('');
		answer([ANA]);
		await vi.advanceTimersByTimeAsync(0);
		expect(s.open).toBe(false);
		expect(s.pick('an')).toBeNull();
	});

	it('closes quietly when the server cannot answer', async () => {
		const s = new Suggester(
			() => Promise.reject(new TypeError('offline')),
			() => [],
			0
		);
		s.input('an');
		await vi.advanceTimersByTimeAsync(0);
		expect(s.open).toBe(false);
	});
});
