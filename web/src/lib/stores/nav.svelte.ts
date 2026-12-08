import type { LabelDto, MailboxDto, MailboxRoleDto } from '@tagmail/api-types';
import type { Api } from '../transport';
import { buildTree, isTreeFolder, type TreeNode } from './tree';

const MORE_ORDER: readonly MailboxRoleDto[] = ['drafts', 'archive', 'all', 'junk', 'trash'];

const ROLE_NAMES: Record<MailboxRoleDto, string> = {
	inbox: 'Inbox',
	all: 'All mail',
	archive: 'Archive',
	drafts: 'Drafts',
	junk: 'Spam',
	sent: 'Sent',
	trash: 'Trash'
};

/** How the UI names a mailbox: system mailboxes by role, others by their path. */
export function mailboxLabel(m: MailboxDto): string {
	if (isInbox(m)) return 'Inbox';
	return m.role ? ROLE_NAMES[m.role] : m.path;
}

/** Unread threads to show next to a mailbox: none for Trash, as in Gmail. */
export function unreadOf(m: MailboxDto): number {
	return m.role === 'trash' ? 0 : m.unread;
}

/** IMAP reserves the name INBOX, case-insensitively, for the inbox. */
export function isInbox(m: MailboxDto): boolean {
	return m.role === 'inbox' || m.name.toUpperCase() === 'INBOX';
}

/** Mailboxes and labels for the left nav and for mapping change payloads to views. */
export class NavStore {
	readonly #api: Api;
	readonly #showHidden: () => boolean;
	#loading: Promise<void> | null = null;

	mailboxes = $state<MailboxDto[]>([]);
	labels = $state<LabelDto[]>([]);
	loaded = $state(false);
	error = $state<string | null>(null);

	/** `showHidden` reads the server-synced "Show hidden folders" setting. */
	constructor(api: Api, showHidden: () => boolean = () => false) {
		this.#api = api;
		this.#showHidden = showHidden;
	}

	inboxIds = $derived(new Set(this.mailboxes.filter(isInbox).map((m) => m.id)));

	/** Unread threads over the inboxes of every account. */
	inboxUnread = $derived(this.mailboxes.filter(isInbox).reduce((sum, m) => sum + m.unread, 0));

	labelName(key: string): string {
		return this.labels.find((l) => l.key === key)?.name ?? key;
	}

	labelColor(key: string): string | null {
		return this.labels.find((l) => l.key === key)?.color ?? null;
	}

	mailboxName(id: number): string {
		const box = this.mailboxes.find((m) => m.id === id);
		return box ? mailboxLabel(box) : 'another folder';
	}

	/** The player's own folders: no role, and hidden ones only when asked for. */
	folders = $derived(
		this.mailboxes
			.filter((m) => !isInbox(m) && isTreeFolder(m, this.#showHidden()))
			.sort((a, b) => a.path.localeCompare(b.path))
	);

	/** System mailboxes for the "More" section, in Gmail's order. */
	specials = $derived(
		this.mailboxes
			.filter((m) => m.role !== null && MORE_ORDER.includes(m.role))
			.sort((a, b) => MORE_ORDER.indexOf(a.role!) - MORE_ORDER.indexOf(b.role!))
	);

	/**
	 * Folders and labels as one tree (a single account's sidebar). `folders`
	 * already left the hidden ones out unless they are shown.
	 */
	tree: TreeNode[] = $derived(
		buildTree({ mailboxes: this.folders, labels: this.labels, showHidden: true })
	);

	/** One account's folder tree, without labels. */
	treeOf(accountId: number): TreeNode[] {
		return buildTree({
			mailboxes: this.folders.filter((m) => m.accountId === accountId),
			labels: [],
			showHidden: true
		});
	}

	/** `fresh`: a running fetch may predate the caller's need, so fetch again after it. */
	load(fresh = false): Promise<void> {
		if (fresh && this.#loading) return this.#loading.then(() => this.load());
		this.#loading ??= this.#fetch().finally(() => (this.#loading = null));
		return this.#loading;
	}

	async #fetch(): Promise<void> {
		try {
			const [mailboxes, labels] = await Promise.all([this.#api.mailboxes(), this.#api.labels()]);
			this.mailboxes = mailboxes;
			this.labels = [...labels].sort((a, b) => a.name.localeCompare(b.name));
			this.error = null;
		} catch (e) {
			this.error = e instanceof Error ? e.message : String(e);
		} finally {
			this.loaded = true;
		}
	}
}
