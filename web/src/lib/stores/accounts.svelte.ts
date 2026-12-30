import type { AccountDto, AccountStatusDto } from '@tagmail/api-types';
import type { Api } from '../transport';

/** Degraded codes the app shows a banner for; the rest only show in account settings. */
export const BANNER_CODES = ['labels_degraded', 'no_sender_address'] as const;
export type BannerCode = (typeof BANNER_CODES)[number];

export interface AccountNotice {
	accountId: number;
	name: string;
	code: BannerCode;
}

/** How often account status refreshes while the app is visible. */
export const STATUS_POLL_MS = 5000;

/** The parts of `document` that status polling follows. */
export type PollDocument = Pick<Document, 'hidden' | 'addEventListener' | 'removeEventListener'>;

/** Spreads hues apart for consecutive ids (golden angle). */
const HUE_STEP = 137.508;
const FULL_CIRCLE = 360;

/** A stable hue for the account marker. */
export function accountHue(id: number): number {
	return Math.round((id * HUE_STEP) % FULL_CIRCLE);
}

export function accountInitial(name: string): string {
	return (name.trim().charAt(0) || '?').toUpperCase();
}

/** Connected accounts and their sync status, for the nav, row markers and banners. */
export class AccountsStore {
	accounts = $state<AccountDto[]>([]);
	status = $state<AccountStatusDto[]>([]);
	loaded = $state(false);
	error = $state<string | null>(null);

	readonly #api: Api;
	#loading: Promise<void> | null = null;

	constructor(api: Api) {
		this.#api = api;
	}

	/** More than one account: views are unified and rows carry account markers. */
	multi = $derived(this.accounts.length > 1);

	notices = $derived(
		this.status.flatMap((s) =>
			BANNER_CODES.filter((code) => s.degraded.includes(code)).map((code) => ({
				accountId: s.id,
				name: s.name,
				code
			}))
		)
	);

	/** Accounts whose server rejects the sign-in: they sync again only once the owner fixes it. */
	authFailed = $derived(this.status.filter((s) => s.problem === 'auth_failed').map((s) => s.id));

	/** Accounts with a problem the owner should look at, in status order. */
	problems = $derived(
		this.status.flatMap((s) => (s.problem ? [{ id: s.id, problem: s.problem }] : []))
	);

	get(id: number): AccountDto | undefined {
		return this.accounts.find((a) => a.id === id);
	}

	name(id: number): string {
		return this.get(id)?.name ?? `Account ${id}`;
	}

	/** `items` grouped in account order; the order within an account stays. */
	inOrder<T extends { accountId: number }>(items: readonly T[]): T[] {
		const rank = new Map(this.accounts.map((a, i) => [a.id, i]));
		const at = (item: T) => rank.get(item.accountId) ?? this.accounts.length;
		return [...items].sort((a, b) => at(a) - at(b));
	}

	/** Shows the new order at once; a rejected one reloads the server's. */
	async reorder(ids: number[]): Promise<void> {
		this.accounts = ids.flatMap((id) => this.get(id) ?? []);
		try {
			await this.#api.reorderAccounts(ids);
		} finally {
			await this.load(true);
		}
	}

	statusOf(id: number): AccountStatusDto | undefined {
		return this.status.find((s) => s.id === id);
	}

	/** `fresh`: a running fetch may predate the caller's need, so fetch again after it. */
	load(fresh = false): Promise<void> {
		if (fresh && this.#loading) return this.#loading.then(() => this.load());
		this.#loading ??= this.#fetch().finally(() => (this.#loading = null));
		return this.#loading;
	}

	/**
	 * Refreshes the status every `STATUS_POLL_MS` while `doc` is visible, and
	 * at once when it shows again; returns the stop.
	 */
	poll(doc: PollDocument = document): () => void {
		let timer: ReturnType<typeof setInterval> | undefined;
		const follow = () => {
			clearInterval(timer);
			timer = doc.hidden ? undefined : setInterval(() => void this.#refresh(), STATUS_POLL_MS);
		};
		const visibility = () => {
			if (!doc.hidden) void this.#refresh();
			follow();
		};
		follow();
		doc.addEventListener('visibilitychange', visibility);
		return () => {
			doc.removeEventListener('visibilitychange', visibility);
			clearInterval(timer);
		};
	}

	/** Status only: the accounts reload on their own change events and after saves. */
	async #refresh(): Promise<void> {
		try {
			this.status = (await this.#api.status()).accounts;
		} catch {
			// The last status stays; the next tick tries again.
		}
	}

	async #fetch(): Promise<void> {
		try {
			const [accounts, status] = await Promise.all([this.#api.accounts(), this.#api.status()]);
			this.accounts = accounts;
			this.status = status.accounts;
			this.error = null;
		} catch (e) {
			this.error = e instanceof Error ? e.message : String(e);
		} finally {
			this.loaded = true;
		}
	}
}
