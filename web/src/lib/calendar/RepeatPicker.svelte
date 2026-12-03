<script lang="ts">
	import {
		WEEKDAYS,
		dayName,
		nthOf,
		ordinalName,
		repeatFor,
		repeatLabel,
		weekdayOf,
		type Repeat,
		type RepeatUnit
	} from './editor';

	let {
		repeat = $bindable(),
		replaceRule = $bindable(),
		startDate
	}: { repeat: Repeat; replaceRule: boolean; startDate: string } = $props();

	const PRESETS: readonly { kind: Repeat['kind']; label: string }[] = [
		{ kind: 'none', label: 'Does not repeat' },
		{ kind: 'daily', label: 'Daily' },
		{ kind: 'weekly', label: 'Weekly' },
		{ kind: 'monthly', label: 'Monthly' },
		{ kind: 'yearly', label: 'Yearly' },
		{ kind: 'custom', label: 'Custom…' }
	];
	const UNITS: readonly { unit: RepeatUnit; one: string; many: string }[] = [
		{ unit: 'daily', one: 'day', many: 'days' },
		{ unit: 'weekly', one: 'week', many: 'weeks' },
		{ unit: 'monthly', one: 'month', many: 'months' },
		{ unit: 'yearly', one: 'year', many: 'years' }
	];

	/** The option chosen while a kept rule asks whether to replace it. */
	let replacing = $state<Repeat['kind'] | null>(null);
	const name = $props.id();
	const start = $derived(weekdayOf(startDate));
	const day = $derived(Number(startDate.slice(8, 10)));

	/** A fresh repeat of `kind`; custom starts from the preset it replaces. */
	function fresh(kind: Repeat['kind']): Repeat {
		if (kind !== 'custom') return repeatFor(kind);
		const was = repeat.kind;
		const unit: RepeatUnit =
			was === 'daily' || was === 'weekly' || was === 'monthly' || was === 'yearly' ? was : 'weekly';
		return { ...repeatFor('custom', unit), weekdays: [start] };
	}

	function pick(kind: Repeat['kind']): void {
		if (repeat.kind === 'kept') replacing = kind;
		else repeat = fresh(kind);
	}

	function replace(): void {
		if (replacing === null) return;
		const kind = replacing;
		replacing = null;
		repeat = fresh(kind);
		replaceRule = true;
	}

	function toggle(w: (typeof WEEKDAYS)[number]): void {
		repeat.weekdays = repeat.weekdays.includes(w)
			? repeat.weekdays.filter((x) => x !== w)
			: [...repeat.weekdays, w];
	}

	function ending(end: Repeat['end']): void {
		repeat.end = end;
		if (end === 'until' && !repeat.until) repeat.until = startDate;
	}
</script>

<fieldset class="repeat">
	<legend>Repeat</legend>
	<select
		aria-label="Repeat"
		value={repeat.kind}
		onchange={(e) => {
			const kind = e.currentTarget.value as Repeat['kind'];
			e.currentTarget.value = repeat.kind;
			pick(kind);
		}}
	>
		{#if repeat.kind === 'kept'}
			<option value="kept">Custom rule (kept)</option>
		{/if}
		{#each PRESETS as p (p.kind)}
			<option value={p.kind}>{p.label}</option>
		{/each}
	</select>
	{#if replacing !== null}
		<div class="replace" role="group" aria-label="Replace the existing rule?">
			<span>Replace the existing rule?</span>
			<button type="button" class="btn" onclick={replace}>Replace</button>
			<button type="button" class="btn" onclick={() => (replacing = null)}>Keep rule</button>
		</div>
	{/if}
	{#if repeat.kind === 'custom'}
		<div class="every">
			<label class="field">
				<span>Every</span>
				<input type="number" min="1" max="999" required bind:value={repeat.interval} />
			</label>
			<label class="field">
				<span>Unit</span>
				<select bind:value={repeat.unit}>
					{#each UNITS as u (u.unit)}
						<option value={u.unit}>{repeat.interval === 1 ? u.one : u.many}</option>
					{/each}
				</select>
			</label>
		</div>
		{#if repeat.unit === 'weekly'}
			<div class="days" role="group" aria-label="On days">
				{#each WEEKDAYS as w (w)}
					<button
						type="button"
						class="day"
						aria-label={dayName(w, true)}
						aria-pressed={w === start || repeat.weekdays.includes(w)}
						disabled={w === start}
						title={w === start ? 'Follows the start date' : undefined}
						onclick={() => toggle(w)}
					>
						{dayName(w).slice(0, 2)}
					</button>
				{/each}
			</div>
		{:else if repeat.unit === 'monthly'}
			<div class="choices" role="radiogroup" aria-label="Monthly on">
				<label class="check">
					<input type="radio" name="{name}-monthly" value="date" bind:group={repeat.monthly} />
					On day {day}
				</label>
				<label class="check">
					<input type="radio" name="{name}-monthly" value="weekday" bind:group={repeat.monthly} />
					On the {ordinalName(nthOf(startDate))}
					{dayName(start, true)}
				</label>
			</div>
		{/if}
		<div class="choices" role="radiogroup" aria-label="Ends">
			<label class="check">
				<input
					type="radio"
					name="{name}-end"
					checked={repeat.end === 'never'}
					onchange={() => ending('never')}
				/>
				Never
			</label>
			<div class="check">
				<label class="check">
					<input
						type="radio"
						name="{name}-end"
						checked={repeat.end === 'until'}
						onchange={() => ending('until')}
					/>
					On date
				</label>
				{#if repeat.end === 'until'}
					<input type="date" aria-label="Last date" min={startDate} bind:value={repeat.until} />
				{/if}
			</div>
			<div class="check">
				<label class="check">
					<input
						type="radio"
						name="{name}-end"
						checked={repeat.end === 'count'}
						onchange={() => ending('count')}
					/>
					After
				</label>
				{#if repeat.end === 'count'}
					<input type="number" aria-label="Occurrences" min="1" bind:value={repeat.count} />
					times
				{/if}
			</div>
		</div>
	{/if}
	{#if repeat.kind !== 'none'}
		<p class="note">{repeatLabel(repeat, startDate)}</p>
	{/if}
</fieldset>

<style>
	fieldset {
		display: grid;
		gap: 6px;
		margin: 0;
		padding: 0;
		border: 0;
	}

	legend {
		color: var(--muted);
		font-size: 12px;
		font-weight: 600;
	}

	.field {
		display: grid;
		gap: 4px;
		min-width: 0;
	}

	.field > span {
		color: var(--muted);
		font-size: 12px;
		font-weight: 600;
	}

	input:not([type='radio']),
	select {
		width: 100%;
		min-height: 38px;
		padding: 6px 10px;
		border: 1px solid var(--line-strong);
		border-radius: 10px;
		background: var(--surface);
		color: var(--ink);
		font: inherit;
	}

	.check input:not([type='radio']) {
		width: auto;
		max-width: 160px;
	}

	.every {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(0, 1.3fr);
		gap: 8px 10px;
	}

	.days {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
	}

	.day {
		width: 36px;
		height: 36px;
		border: 1px solid var(--line-strong);
		border-radius: 50%;
		background: var(--surface);
		color: var(--ink);
		font: inherit;
		font-size: 13px;
		cursor: pointer;
	}

	.day[aria-pressed='true'] {
		border-color: var(--accent);
		background: var(--accent);
		color: var(--accent-ink);
	}

	.day:disabled {
		cursor: default;
		opacity: 0.75;
	}

	.choices {
		display: grid;
		gap: 6px;
	}

	.check {
		display: flex;
		align-items: center;
		gap: 8px;
	}

	.replace {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 8px;
	}

	.replace span,
	.note {
		margin: 0;
		color: var(--muted);
		font-size: 13px;
	}

	@media (max-width: 720px) {
		input:not([type='radio']),
		select {
			min-height: 44px;
		}

		.day {
			width: 44px;
			height: 44px;
		}
	}
</style>
