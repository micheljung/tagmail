import type {
	AddressDto,
	ChangesDto,
	ContactDto,
	ContactPatchDto,
	NewContactDto
} from '@tagmail/api-types';
import { compareContacts } from '../contacts/contacts';
import type { Api } from '../transport';

const RETRY_MS = 30_000;

/**
 * The address book, loaded on first use. Names in mail and calendar come
 * from here, so it also answers "who is this address?" without a request.
 */
export class ContactsStore {
	contacts = $state.raw<ContactDto[]>([]);
	loaded = $state(false);
	error = $state<unknown>(null);

	readonly #api: Api;
	#loading: Promise<void> | null = null;
	#failedAt = -Infinity;
	readonly #byEmail = $derived.by(() => {
		const map = new Map<string, ContactDto>();
		for (const c of this.contacts) {
			for (const e of c.emails) {
				const key = e.value.toLowerCase();
				if (!map.has(key)) map.set(key, c);
			}
		}
		return map;
	});

	constructor(api: Api) {
		this.#api = api;
	}

	/** Loads once; later calls wait for that load. A failed load is tried again next time. */
	ensure(): Promise<void> {
		this.#loading ??= this.load().catch((e: unknown) => {
			this.#loading = null;
			this.#failedAt = Date.now();
			throw e;
		});
		return this.#loading;
	}

	async load(): Promise<void> {
		try {
			this.contacts = await this.#api.contacts();
			this.error = null;
			this.loaded = true;
		} catch (e) {
			this.error = e;
			throw e;
		}
	}

	/** After logout. */
	clear(): void {
		this.#loading = null;
		this.contacts = [];
		this.loaded = false;
		this.error = null;
	}

	get(id: number): ContactDto | undefined {
		return this.contacts.find((c) => c.id === id);
	}

	/** The contact owning `email`; starts loading the address book the first time. */
	byEmail(email: string | null | undefined): ContactDto | undefined {
		if (!email) return undefined;
		// Rows render often; after a failure (offline) only try again now and then.
		if (!this.loaded && Date.now() - this.#failedAt > RETRY_MS) {
			void this.ensure().catch(() => undefined);
		}
		return this.#byEmail.get(email.toLowerCase());
	}

	/** `a` with its contact's name, when the address belongs to a contact. */
	named<T extends AddressDto | null>(a: T): T {
		const c = a ? this.byEmail(a.email) : undefined;
		return c && a ? { ...a, name: c.name } : a;
	}

	async create(contact: NewContactDto): Promise<ContactDto> {
		const created = await this.#api.createContact(contact);
		this.#put(created);
		return created;
	}

	/** Shows the change at once; the server's answer replaces it, a failure restores it. */
	async update(id: number, change: ContactPatchDto): Promise<ContactDto> {
		const before = this.get(id);
		if (before) this.#put({ ...before, ...change });
		try {
			const saved = await this.#api.updateContact(id, change);
			// Deleted meanwhile: a late answer must not bring it back.
			if (this.get(id)) this.#put(saved);
			return saved;
		} catch (e) {
			if (before && this.get(id)) this.#put(before);
			throw e;
		}
	}

	async remove(id: number): Promise<void> {
		const before = this.get(id);
		this.#drop(id);
		try {
			await this.#api.deleteContact(id);
		} catch (e) {
			if (before) this.#put(before);
			throw e;
		}
	}

	/** Applies `contact` entries of the change feed. */
	changes(page: ChangesDto): void {
		if (!this.loaded) return;
		for (const c of page.changes) {
			if (c.entity !== 'contact') continue;
			const payload = c.payload as ContactDto | null;
			if (c.op.kind === 'delete' || !payload) this.#drop(c.id);
			else this.#put(payload);
		}
	}

	#put(contact: ContactDto): void {
		this.contacts = [...this.contacts.filter((c) => c.id !== contact.id), contact].sort(
			compareContacts
		);
	}

	#drop(id: number): void {
		this.contacts = this.contacts.filter((c) => c.id !== id);
	}
}
