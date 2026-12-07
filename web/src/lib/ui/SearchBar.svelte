<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { accounts } from '#lib/stores/index.ts';
	import { isDesktop } from '#lib/transport/index.ts';
	import { headerSearch, type SearchScope } from './headerSearch.svelte.ts';
	import Icon from './Icon.svelte';
	import { matchSettings, settingsIndex, type SettingsEntry } from './settingsIndex.ts';

	let { query = '', scope = 'mail' }: { query?: string; scope?: SearchScope } = $props();

	const OPERATORS: { token: string; hint: string }[] = [
		{ token: 'from:', hint: 'sender' },
		{ token: 'to:', hint: 'recipient' },
		{ token: 'subject:', hint: 'words in the subject' },
		{ token: 'label:', hint: 'has a label' },
		{ token: 'in:', hint: 'inbox, sent, trash, anywhere' },
		{ token: 'is:unread', hint: 'unread only' },
		{ token: 'is:starred', hint: 'starred only' },
		{ token: 'has:attachment', hint: 'with files' },
		{ token: 'after:', hint: 'yyyy/mm/dd' },
		{ token: 'before:', hint: 'yyyy/mm/dd' },
		{ token: '"…"', hint: 'exact phrase' },
		{ token: '-', hint: 'exclude a term' }
	];
	const LABELS: Record<SearchScope, string> = {
		mail: 'Search mail',
		contacts: 'Search contacts',
		calendar: 'Search events',
		settings: 'Search settings'
	};
	/** How long a settings result keeps its section in view while the page loads around it. */
	const SECTION_SETTLE_MS = 2000;
	const USER_SCROLLS = ['wheel', 'touchstart', 'keydown', 'pointerdown'] as const;

	/**
	 * Mail's query; the other scopes keep theirs in `headerSearch`. Text typed
	 * and left unsubmitted is dropped once another section's search takes over.
	 */
	let mailValue = $derived.by(() => {
		void scope;
		return query;
	});
	let open = $state(false);
	let input: HTMLInputElement;
	let form: HTMLFormElement;
	let results: HTMLUListElement | undefined = $state();

	const label = $derived(LABELS[scope]);
	const value = $derived(scope === 'mail' ? mailValue : headerSearch[scope]);
	const settingsHits = $derived(
		scope === 'settings'
			? matchSettings(
					settingsIndex({
						desktop: isDesktop(),
						accounts: accounts.accounts.map((a) => ({ id: a.id, name: a.name }))
					}),
					headerSearch.settings
				)
			: []
	);
	const panel = $derived(
		!open
			? null
			: scope === 'mail'
				? 'hints'
				: scope === 'settings' && value.trim()
					? 'settings'
					: null
	);

	function setValue(v: string): void {
		if (scope === 'mail') mailValue = v;
		else headerSearch[scope] = v;
	}

	export function focus(): void {
		input.focus();
		input.select();
	}

	function submit(event: SubmitEvent) {
		event.preventDefault();
		const q = value.trim();
		if (!q) return;
		if (scope === 'mail') {
			open = false;
			input.blur();
			void goto(`/search?q=${encodeURIComponent(q)}`);
		} else if (scope === 'settings') {
			if (settingsHits[0]) void openSetting(settingsHits[0]);
		} else if (headerSearch.focusResults?.()) {
			open = false;
		}
	}

	async function openSetting(entry: SettingsEntry): Promise<void> {
		open = false;
		headerSearch.settings = '';
		input.blur();
		const [path, id] = entry.href.split('#');
		await goto(path, { replaceState: path === page.url.pathname });
		if (!id) return;
		// Account sections render once the account loaded, and sections above
		// can still grow: keep the heading at the top until the page settles or
		// the user scrolls.
		const until = performance.now() + SECTION_SETTLE_MS;
		let lastTop: number | null = null;
		let stopped = false;
		const stop = () => (stopped = true);
		for (const type of USER_SCROLLS) addEventListener(type, stop, { once: true, passive: true });
		const follow = () => {
			const target = document.getElementById(id);
			if (target && target.getBoundingClientRect().top !== lastTop) {
				target.scrollIntoView({ block: 'start' });
				lastTop = target.getBoundingClientRect().top;
			}
			if (!stopped && page.url.pathname === path && performance.now() < until) {
				requestAnimationFrame(follow);
			} else {
				for (const type of USER_SCROLLS) removeEventListener(type, stop);
			}
		};
		follow();
	}

	function insert(token: string) {
		const text = token === '"…"' ? '""' : token;
		const sep = mailValue && !mailValue.endsWith(' ') ? ' ' : '';
		mailValue = mailValue + sep + text;
		input.focus();
		const caret = token === '"…"' ? mailValue.length - 1 : mailValue.length;
		requestAnimationFrame(() => input.setSelectionRange(caret, caret));
	}

	function onfocusout(event: FocusEvent) {
		if (!form.contains(event.relatedTarget as Node | null)) open = false;
	}

	function onkeydown(event: KeyboardEvent) {
		if (event.key === 'Escape') {
			// A filter clears first, then the field lets go.
			if (scope !== 'mail' && value) {
				event.stopPropagation();
				setValue('');
				return;
			}
			open = false;
			input.blur();
		} else if (event.key === 'ArrowDown' && scope !== 'mail') {
			const first = results?.querySelector<HTMLElement>('a');
			if (first) first.focus();
			else if (!headerSearch.focusResults?.()) return;
			event.preventDefault();
		}
	}

	function onresultkey(event: KeyboardEvent) {
		const links = [...(results?.querySelectorAll<HTMLElement>('a') ?? [])];
		const at = links.indexOf(document.activeElement as HTMLElement);
		if (event.key === 'ArrowDown' && at < links.length - 1) links[at + 1].focus();
		else if (event.key === 'ArrowUp') (at > 0 ? links[at - 1] : input).focus();
		else if (event.key === 'Escape') input.focus();
		else return;
		event.preventDefault();
	}
</script>

<form
	class="search"
	class:open={panel !== null}
	role="search"
	bind:this={form}
	onsubmit={submit}
	{onfocusout}
>
	<label class="field">
		<Icon name="search" size={19} />
		<span class="sr-only">{label}</span>
		<input
			bind:this={input}
			bind:value={() => value, setValue}
			type="search"
			placeholder={label}
			autocomplete="off"
			spellcheck="false"
			aria-describedby={scope === 'mail' ? 'search-hints' : undefined}
			aria-controls={panel === 'settings' && settingsHits.length > 0 ? 'search-results' : undefined}
			onfocus={() => (open = true)}
			{onkeydown}
		/>
		<kbd class="slash" aria-hidden="true">/</kbd>
	</label>
	<!-- A press inside the panel keeps focus in the field: WebKit doesn't focus a tapped
	     link or button, so the field's focusout would close the panel before the click. -->
	{#if scope === 'mail'}
		<!-- svelte-ignore a11y_no_static_element_interactions -->
		<div
			class="hints"
			id="search-hints"
			hidden={panel !== 'hints'}
			onmousedown={(e) => e.preventDefault()}
		>
			<p class="title">Narrow it down</p>
			<ul>
				{#each OPERATORS as op (op.token)}
					<li>
						<button type="button" onclick={() => insert(op.token)}>
							<code>{op.token}</code><span>{op.hint}</span>
						</button>
					</li>
				{/each}
			</ul>
		</div>
	{:else if scope === 'settings'}
		<!-- svelte-ignore a11y_no_static_element_interactions -->
		<div class="hints" hidden={panel !== 'settings'} onmousedown={(e) => e.preventDefault()}>
			{#if settingsHits.length > 0}
				<ul class="hits" id="search-results" aria-label="Settings" bind:this={results}>
					{#each settingsHits as hit (hit.href)}
						<li>
							<a
								href={hit.href}
								onkeydown={onresultkey}
								onclick={(e) => {
									if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
									e.preventDefault();
									void openSetting(hit);
								}}
							>
								<span class="hit-title">{hit.title}</span>
								{#if hit.page !== hit.title}<span class="hit-page">{hit.page}</span>{/if}
							</a>
						</li>
					{/each}
				</ul>
			{:else}
				<p class="none" role="status">No settings match “{value.trim()}”</p>
			{/if}
		</div>
	{/if}
</form>

<style>
	.search {
		position: relative;
		flex: 1;
		max-width: 720px;
	}

	.field {
		display: flex;
		align-items: center;
		gap: 10px;
		height: 46px;
		padding: 0 14px 0 16px;
		border: 1px solid transparent;
		border-radius: 14px;
		background: var(--surface);
		color: var(--muted);
		transition:
			box-shadow 140ms var(--ease),
			border-radius 140ms var(--ease);
	}

	.open .field {
		border-color: var(--line);
		border-radius: 14px 14px 0 0;
		box-shadow: var(--shadow);
	}

	input {
		flex: 1;
		min-width: 0;
		height: 100%;
		border: 0;
		outline: none;
		background: transparent;
		color: var(--ink);
		font-size: 15px;
	}

	input::-webkit-search-cancel-button {
		cursor: pointer;
	}

	.slash {
		opacity: 0.8;
	}

	.open .slash {
		display: none;
	}

	.hints {
		position: absolute;
		left: 0;
		right: 0;
		top: 100%;
		z-index: 30;
		padding: 10px 10px 12px;
		border: 1px solid var(--line);
		border-top: 0;
		border-radius: 0 0 14px 14px;
		background: var(--surface-raised);
		box-shadow: var(--shadow-lg);
	}

	.title {
		margin: 2px 8px 8px;
		color: var(--muted);
		font-size: 11px;
		font-weight: 650;
		letter-spacing: 0.08em;
		text-transform: uppercase;
	}

	ul {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
		gap: 2px;
		margin: 0;
		padding: 0;
		list-style: none;
	}

	li button {
		display: flex;
		align-items: baseline;
		gap: 10px;
		width: 100%;
		padding: 7px 8px;
		border: 0;
		border-radius: 8px;
		background: none;
		text-align: left;
		cursor: pointer;
	}

	li button:hover,
	li button:focus-visible {
		background: var(--hover);
	}

	code {
		font-family: var(--font-mono);
		font-size: 12.5px;
		color: var(--accent);
	}

	li span {
		color: var(--muted);
		font-size: 12.5px;
	}

	.hits {
		grid-template-columns: minmax(0, 1fr);
	}

	.hits a {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 12px;
		padding: 9px 10px;
		border-radius: 8px;
		color: var(--ink);
		text-decoration: none;
	}

	.hits a:hover,
	.hits a:focus-visible {
		outline: none;
		background: var(--hover);
	}

	.hits .hit-title {
		color: var(--ink);
		font-size: 14px;
	}

	.hits .hit-page {
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}

	.none {
		margin: 6px 10px;
		color: var(--muted);
	}

	@media (max-width: 720px) {
		.field {
			height: 42px;
		}

		.slash {
			display: none;
		}

		ul {
			grid-template-columns: 1fr 1fr;
		}
	}

	@media (max-width: 720px) {
		/* The header's rounded bar is the field; the hint panel drops below it. */
		.field,
		.open .field {
			height: 100%;
			padding: 0 4px;
			border-color: transparent;
			border-radius: 0;
			background: none;
			box-shadow: none;
		}

		/* The input's intrinsic width would push the header's buttons off a narrow phone.
		   Static, so the panel below lines up with the whole bar, not the field. */
		.search {
			position: static;
			align-self: stretch;
			min-width: 0;
			max-width: none;
		}

		.hints {
			left: 0;
			right: 0;
			top: calc(100% + 8px);
			border: 1px solid var(--line);
			border-radius: var(--radius);
		}

		.slash {
			display: none;
		}
	}
</style>
