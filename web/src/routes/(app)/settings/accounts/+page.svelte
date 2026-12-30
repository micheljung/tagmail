<script lang="ts">
	import { APP_NAME } from '#lib/document-title.ts';
	import { composer } from '#lib/compose/composer.svelte.ts';
	import { accounts, toasts } from '#lib/stores/index.ts';
	import type { DiscoveredAccountDto } from '@tagmail/api-types';
	import { ApiError, api, type AccountTestDto } from '#lib/transport/index.ts';
	import GoogleStart from '#lib/ui/GoogleStart.svelte';
	import AccountFields from '#lib/ui/AccountFields.svelte';
	import AccountMarker from '#lib/ui/AccountMarker.svelte';
	import {
		addModeOf,
		discoverable,
		domainOf,
		emptyForm,
		foreignHosts,
		isOauth,
		newAccountOf,
		oauthStartOf,
		serversOf,
		withDiscovered,
		withoutServers,
		type AccountForm,
		type AddMode
	} from '#lib/ui/accountForm.ts';
	import {
		authBadgeLabel,
		authFailedText,
		syncBadgeLabel,
		syncFailingText
	} from '#lib/ui/accountProblem.ts';
	import { degradedText, phaseText } from '#lib/ui/accountStatus.ts';
	import { errorText } from '#lib/ui/errors.ts';
	import Icon from '#lib/ui/Icon.svelte';
	import { onMount, tick } from 'svelte';

	let adding = $state(false);
	let form = $state<AccountForm>(emptyForm());
	let errors = $state<Record<string, string>>({});
	let error = $state<string | null>(null);
	let busy = $state<'test' | 'save' | 'google' | null>(null);
	let googleAvailable = $state(false);
	let choice = $state<AddMode | null>(null);
	let test = $state<AccountTestDto | null>(null);
	/** The settings the last passing test used; saving needs a pass for the current ones. */
	let testedWith = $state<string | null>(null);

	/** The server fields as discovery last left them; anything else is the owner's edit. */
	let filled = $state(serversOf(emptyForm()));
	/** The username discovery last filled; the owner's own username is never replaced. */
	let filledUsername: string | null = null;
	/** The address last looked up, so leaving the field again asks nothing new. */
	let asked: string | null = null;
	/** The address being looked up. */
	let looking = $state<string | null>(null);
	let discovered = $state<{ domain: string; found: DiscoveredAccountDto | null } | null>(null);

	let moving = false;

	async function move(from: number, by: -1 | 1, button: HTMLElement) {
		const ids = accounts.accounts.map((a) => a.id);
		const to = from + by;
		if (moving || to < 0 || to >= ids.length) return;
		moving = true;
		[ids[from], ids[to]] = [ids[to], ids[from]];
		error = null;
		try {
			const saved = accounts.reorder(ids);
			// Moving the row drops the focus.
			await tick();
			button.focus();
			await saved;
			// The From list follows the account order.
			await composer.reloadIdentities().catch(() => undefined);
		} catch (e) {
			error = errorText(e);
		} finally {
			moving = false;
		}
	}

	const current = $derived(JSON.stringify(newAccountOf(form)));
	const tested = $derived(testedWith === current);
	const mode = $derived(addModeOf(googleAvailable, choice));

	onMount(() => {
		void accounts.load();
		// Without the answer the password form stays the only way to add an account.
		api
			.oauthProviders()
			.then((p) => (googleAvailable = p.google))
			.catch(() => undefined);
	});

	function failed(e: unknown) {
		if (e instanceof ApiError && e.field) errors = { [e.field]: e.message };
		else error = errorText(e);
	}

	async function runTest() {
		busy = 'test';
		errors = {};
		error = null;
		const settings = current;
		try {
			test = await api.testNewAccount(newAccountOf(form));
			testedWith = test.imap.ok && test.smtp.ok ? settings : null;
		} catch (e) {
			test = null;
			failed(e);
		} finally {
			busy = null;
		}
	}

	async function discover() {
		const email = discoverable(form, filled);
		if (!email || email === asked) return;
		asked = email;
		looking = email;
		const domain = domainOf(email);
		try {
			const found = await api.discoverAccount({ email });
			// The owner may have changed the address or a server meanwhile.
			if (discoverable(form, filled) !== email) return;
			form = withDiscovered(form, found, email, filledUsername);
			filled = serversOf(form);
			filledUsername = form.username;
			discovered = { domain, found };
		} catch (e) {
			if (!(e instanceof ApiError && e.status === 404)) {
				// Not an answer: the next try may work, and there is nothing to tell.
				if (asked === email) asked = null;
				return;
			}
			if (form.email.trim() !== email) return;
			// Servers found for an earlier address do not belong to this one.
			if (serversOf(form) === filled && filled !== serversOf(emptyForm())) {
				form = withoutServers(form);
				filled = serversOf(form);
			}
			discovered = { domain, found: null };
		} finally {
			if (looking === email) looking = null;
		}
	}

	async function startGoogle(event: SubmitEvent) {
		event.preventDefault();
		busy = 'google';
		errors = {};
		error = null;
		try {
			const { url } = await api.startGoogleOauth(oauthStartOf(form));
			window.location.assign(url);
		} catch (e) {
			failed(e);
			busy = null;
		}
	}

	async function save(event: SubmitEvent) {
		event.preventDefault();
		if (!tested) return void runTest();
		busy = 'save';
		errors = {};
		error = null;
		try {
			const account = await api.createAccount(newAccountOf(form));
			await accounts.load();
			toasts.show(`Added ${account.name}; the first sync is starting`);
			adding = false;
			form = emptyForm();
			test = null;
			testedWith = null;
			filled = serversOf(form);
			filledUsername = null;
			asked = null;
			discovered = null;
		} catch (e) {
			failed(e);
		} finally {
			busy = null;
		}
	}
</script>

<svelte:head>
	<title>Accounts · {APP_NAME}</title>
</svelte:head>

<div class="settings">
	<h1 tabindex="-1">Accounts</h1>
	<p class="lead">Every mail account syncs on its own; the inbox and labels show them together.</p>

	{#if error}<p class="error" role="alert">{error}</p>{/if}

	<section aria-labelledby="accounts-title">
		<h2 id="accounts-title">Your accounts</h2>
		{#if !accounts.loaded}
			<p class="muted">Loading…</p>
		{:else if accounts.accounts.length === 0}
			<p class="muted">No accounts yet. Add one below.</p>
		{:else}
			<ul class="items">
				{#each accounts.accounts as account, i (account.id)}
					{@const status = accounts.statusOf(account.id)}
					{@const problem = status?.problem ?? null}
					{@const failed = problem !== null}
					<li data-account={account.id}>
						<AccountMarker id={account.id} name={account.name} size={30} />
						<div class="what">
							<strong>{account.name}</strong>
							<span class="muted">{account.email ?? 'No sender address'}</span>
							<span class="phase" class:live={status?.phase === 'live'} class:failed>
								{#if failed}<Icon name="alert" size={14} />{/if}
								{phaseText(status, account.status)}
							</span>
							{#if problem === 'auth_failed'}
								<span class="cause">
									{authFailedText({ host: account.imapHost, oauth: isOauth(account) })}
								</span>
							{:else if problem === 'sync_failing'}
								<span class="cause">
									{syncFailingText(account.imapHost)}
									{#if status?.lastError}Last error: {status.lastError}.{/if}
								</span>
							{/if}
							{#if status && status.degraded.length > 0}
								<ul class="degraded" aria-label="Limitations">
									{#each status.degraded as code (code)}<li>{degradedText(code)}</li>{/each}
								</ul>
							{/if}
						</div>
						{#if accounts.multi}
							<div class="order">
								<button
									type="button"
									aria-label="Move {account.name} up"
									aria-disabled={i === 0}
									onclick={(e) => move(i, -1, e.currentTarget)}
								>
									<Icon name="up" size={18} />
								</button>
								<button
									type="button"
									aria-label="Move {account.name} down"
									aria-disabled={i === accounts.accounts.length - 1}
									onclick={(e) => move(i, 1, e.currentTarget)}
								>
									<Icon name="down" size={18} />
								</button>
							</div>
						{/if}
						{#if failed}
							<a
								class="btn primary"
								href="/settings/accounts/{account.id}"
								aria-label={problem === 'auth_failed'
									? authBadgeLabel(account.name)
									: syncBadgeLabel(account.name)}
							>
								{problem === 'auth_failed' ? 'Fix' : 'Check'}
							</a>
						{:else}
							<a class="btn" href="/settings/accounts/{account.id}">Edit</a>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</section>

	<section aria-labelledby="add-title">
		<h2 id="add-title">Add an account</h2>
		{#if adding && mode === 'google'}
			<form class="add" onsubmit={startGoogle}>
				<GoogleStart bind:form {errors} />
				<div class="actions">
					<button class="btn primary" type="submit" disabled={busy !== null}>
						{busy === 'google' ? 'Redirecting…' : 'Sign in with Google'}
					</button>
					<button class="btn" type="button" onclick={() => (choice = 'password')}>
						Use an app password instead
					</button>
					<button class="btn" type="button" onclick={() => (adding = false)}>Cancel</button>
				</div>
			</form>
		{:else if adding}
			<form class="add" onsubmit={save}>
				<AccountFields bind:form {errors} {test} creating onaddressblur={discover} />
				{#if looking}
					<p class="hint" role="status">Looking up settings for {domainOf(looking)}…</p>
				{:else if discovered && discovered.domain === domainOf(form.email)}
					{@const found = discovered.found}
					{#if found}
						<p class="hint" role="status">
							Found settings for {discovered.domain}: IMAP {found.imapHost}, SMTP {found.smtpHost}
							({found.source === 'ispdb'
								? 'from Mozilla’s ISP database'
								: 'published by the provider'}).
						</p>
						{#if foreignHosts(found, discovered.domain).length > 0}
							<p class="warn" role="alert">
								These servers are not under {discovered.domain}; check them before entering your
								password.
							</p>
						{/if}
					{:else}
						<p class="hint" role="status">
							No published settings for {discovered.domain}; enter the servers below.
						</p>
					{/if}
				{/if}
				<div class="actions">
					<button class="btn" type="button" onclick={runTest} disabled={busy !== null}>
						<Icon name="sync" size={16} />{busy === 'test' ? 'Testing…' : 'Test connection'}
					</button>
					<button class="btn primary" type="submit" disabled={busy !== null || !tested}>
						<Icon name="plus" size={16} />Add account
					</button>
					<button class="btn" type="button" onclick={() => (adding = false)}>Cancel</button>
					{#if googleAvailable}
						<button class="btn" type="button" onclick={() => (choice = 'google')}>
							Sign in with Google instead
						</button>
					{/if}
					{#if !tested}<span class="hint">Test the connection to add the account.</span>{/if}
				</div>
			</form>
		{:else}
			<button
				class="btn primary"
				onclick={() => {
					choice = null;
					adding = true;
				}}
			>
				<Icon name="plus" size={16} />Add account
			</button>
		{/if}
	</section>
</div>

<style>
	.settings {
		height: 100%;
		padding: 28px 36px 48px;
		overflow-y: auto;
	}

	h1 {
		margin: 0;
		font-size: 24px;
		font-weight: 600;
		letter-spacing: -0.015em;
		outline: none;
	}

	.lead {
		margin: 6px 0 26px;
		color: var(--muted);
	}

	section {
		max-width: 820px;
		margin-bottom: 30px;
	}

	h2 {
		margin: 0 0 10px;
		font-size: 15px;
		font-weight: 650;
	}

	.items {
		margin: 0;
		padding: 0;
		border: 1px solid var(--line);
		border-radius: var(--radius);
		list-style: none;
	}

	.items > li {
		display: flex;
		align-items: center;
		gap: 14px;
		padding: 14px 16px;
		border-bottom: 1px solid var(--line);
	}

	.items > li:last-child {
		border-bottom: 0;
	}

	.order {
		display: flex;
		flex-direction: column;
	}

	.order button {
		display: grid;
		place-items: center;
		width: 36px;
		height: 28px;
		border: 0;
		border-radius: 8px;
		background: none;
		color: var(--ink-2);
		cursor: pointer;
	}

	.order button:hover {
		background: var(--hover);
	}

	.order button[aria-disabled='true'] {
		background: none;
		cursor: default;
		opacity: 0.3;
	}

	.what {
		display: grid;
		flex: 1;
		gap: 2px;
		min-width: 0;
	}

	.what strong {
		font-weight: 600;
	}

	.phase {
		color: var(--ink-2);
		font-size: 12.5px;
	}

	.phase.live {
		color: var(--ok);
	}

	.phase.failed {
		display: inline-flex;
		align-items: center;
		gap: 5px;
		color: var(--danger);
		font-weight: 600;
	}

	.cause {
		color: var(--ink-2);
		font-size: 12.5px;
	}

	.degraded {
		margin: 4px 0 0;
		padding-left: 18px;
		color: var(--danger);
		font-size: 12.5px;
	}

	.add {
		display: grid;
		gap: 16px;
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 10px;
	}

	.hint,
	.muted {
		color: var(--muted);
		font-size: 13px;
	}

	.warn {
		margin: 0;
		color: var(--danger);
		font-size: 13px;
	}

	.error {
		max-width: 820px;
		padding: 10px 12px;
		border-radius: 10px;
		background: var(--danger-soft);
		color: var(--danger);
	}

	@media (max-width: 720px) {
		.settings {
			padding: 20px 16px 40px;
		}
	}
</style>
