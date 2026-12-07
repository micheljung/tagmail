import { fold } from '#lib/contacts/contacts.ts';

/** A settings page or one of its sections, as the settings search lists it. */
export interface SettingsEntry {
	title: string;
	/** The page it is on; the same as `title` for the page itself. */
	page: string;
	href: string;
	/** Other words it answers to. */
	terms?: string;
}

const MAX_RESULTS = 8;

/**
 * Every place the settings search can go to. The desktop app has its own
 * device page instead of sessions, passkeys and push; account sections are
 * listed once per account.
 */
export function settingsIndex(opts: {
	desktop: boolean;
	accounts: readonly { id: number; name: string }[];
}): SettingsEntry[] {
	const page = (title: string, href: string, terms?: string): SettingsEntry[] => [
		{ title, page: title, href, terms }
	];
	const sections = (
		pageTitle: string,
		href: string,
		list: [title: string, id: string, terms?: string][]
	): SettingsEntry[] =>
		list.map(([title, id, terms]) => ({ title, page: pageTitle, href: `${href}#${id}`, terms }));

	const entries: SettingsEntry[] = [
		...page('Accounts', '/settings/accounts', 'mail imap smtp'),
		...sections('Accounts', '/settings/accounts', [
			['Add an account', 'add-title', 'new imap gmail google oauth']
		])
	];
	for (const a of opts.accounts) {
		entries.push(
			...sections(a.name, `/settings/accounts/${a.id}`, [
				['Send mail as', 'identities-title', 'identity identities signature from address alias'],
				['Connection', 'connection-title', 'imap smtp server host port password sign-in'],
				['Calendar', 'caldav-title', 'caldav events'],
				['Contacts', 'carddav-title', 'carddav address book'],
				['Sync', 'status-title', 'status'],
				['Delete account', 'delete-title', 'remove']
			])
		);
	}
	entries.push(
		...page('Labels & folders', '/settings/labels', 'tags'),
		...sections('Labels & folders', '/settings/labels', [
			['Folders', 'folders-title', 'mailbox'],
			['New label', 'new-title', 'create add tag'],
			['Export and import', 'transfer-title', 'backup'],
			['Your labels', 'labels-title', 'rename colour color delete tags']
		])
	);
	if (opts.desktop) {
		entries.push(
			...page('This device', '/settings/desktop', 'desktop app'),
			...sections('This device', '/settings/desktop', [
				['Server', 'server-title', 'address pair'],
				['Offline mail', 'offline-title', 'cache storage download'],
				['App', 'app-title', 'startup autostart tray notifications']
			])
		);
	} else {
		entries.push(
			...page('Devices & sessions', '/settings/devices', 'security'),
			...sections('Devices & sessions', '/settings/devices', [
				['Pair the desktop app', 'pair-title', 'desktop code'],
				['Passkeys', 'passkeys-title', 'webauthn security key sign in login'],
				['Browser sessions', 'sessions-title', 'sign out revoke login'],
				['Paired devices', 'devices-title', 'desktop revoke']
			]),
			...page('Notifications', '/settings/notifications', 'push alerts'),
			...sections('Notifications', '/settings/notifications', [
				['This device', 'device-title', 'push browser'],
				['Reminders', 'zone-title', 'calendar events time zone'],
				['Other devices', 'others-title', 'push']
			])
		);
	}
	return entries;
}

/**
 * Entries holding every word of `query` in their title, page or terms;
 * titles that start with the first word come first.
 */
export function matchSettings(entries: readonly SettingsEntry[], query: string): SettingsEntry[] {
	const words = fold(query).split(/\s+/).filter(Boolean);
	if (words.length === 0) return [];
	const scored: { entry: SettingsEntry; rank: number }[] = [];
	for (const entry of entries) {
		const title = fold(entry.title);
		const text = `${title} ${fold(entry.page)} ${fold(entry.terms ?? '')}`;
		if (!words.every((w) => text.includes(w))) continue;
		const rank = title.startsWith(words[0]) ? 0 : title.includes(words[0]) ? 1 : 2;
		scored.push({ entry, rank });
	}
	return scored
		.sort((a, b) => a.rank - b.rank)
		.slice(0, MAX_RESULTS)
		.map((s) => s.entry);
}
