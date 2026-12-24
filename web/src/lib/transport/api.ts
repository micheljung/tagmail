import { decodeIdIndex } from '@tagmail/api-types';
import type {
	AccountDto,
	AccountPatchDto,
	AccountsDto,
	AccountTestDto,
	AddressBookDto,
	AddressBookPatchDto,
	AddressBooksDto,
	ApiErrorDto,
	ApiTransport,
	CalApplyDto,
	CalEditDto,
	CaldavDiscoveryDto,
	CaldavSettingsDto,
	CaldavSettingsInputDto,
	CalendarDto,
	CalendarEventsDto,
	CalendarPatchDto,
	CalendarTargetDto,
	CalendarsDto,
	CalImportDto,
	CalRsvpDto,
	CarddavDiscoveryDto,
	CarddavSettingsDto,
	CarddavSettingsInputDto,
	ChangesDto,
	ConfirmHostDto,
	ContactImportDto,
	ContactImportResultDto,
	ContactPatchDto,
	ContactsDto,
	ContactSuggestionDto,
	ContactSuggestionsDto,
	ContactWriteDto,
	CurrentAuthDto,
	DesktopPairDto,
	DesktopSettingsDto,
	DesktopSettingsPatchDto,
	DesktopStatusDto,
	DeviceDto,
	DevicesDto,
	DiscoveredAccountDto,
	DiscoverRequestDto,
	EventDetailDto,
	EventInstanceDto,
	FolderSettingsDto,
	FolderSettingsPatchDto,
	ImageSendersDto,
	InvitationDto,
	LabelDto,
	MailboxDto,
	MessageDto,
	NewContactDto,
	OauthFinishDto,
	OauthFinishedDto,
	OauthProvidersDto,
	OauthStartDto,
	OauthStartedDto,
	PairingCodeDto,
	PasskeyChallengeDto,
	PasskeyDto,
	PasskeysDto,
	PushKeyDto,
	PushSubscribeDto,
	PushSubscriptionDto,
	PushSubscriptionPatchDto,
	ReminderSettingsDto,
	ReminderSettingsPatchDto,
	SessionDto,
	SessionsDto,
	StatusDto,
	ThreadDetailDto,
	ThreadsDto,
	VersionDto
} from '@tagmail/api-types';
import { CSRF_HEADER, CSRF_VALUE } from './http';
import type {
	AttachmentDto,
	ConvertMailboxDto,
	DeleteMailboxDto,
	DraftDto,
	FolderJobDto,
	FolderJobQueuedDto,
	DraftInputDto,
	IdentitiesDto,
	IdentityDto,
	IdentityPatchDto,
	LabelChangeDto,
	LabelExportDto,
	LabelImportResultDto,
	LabelJobDto,
	LabelJobsDto,
	LabelPatchDto,
	MailboxChangedDto,
	NewAccountDto,
	NewIdentityDto,
	NewLabelDto,
	NewOpDto,
	OpDto,
	OpsDto,
	OutboxDto,
	OutboxItemDto,
	ReplyDraftDto,
	ReplyMode,
	SendDto,
	SendStatusDto
} from '@tagmail/api-types';

export const CURSOR_HEADER = 'x-tagmail-cursor';
/** `offline` when the desktop answered a search from local mail only. */
export const PARTIAL_HEADER = 'x-tagmail-partial';

export class ApiError extends Error {
	readonly status: number;
	readonly code: string;
	readonly field: string | undefined;
	/** A 409 `changed` folder's current message count, to confirm again. */
	readonly messages: number | undefined;

	constructor(status: number, body: ApiErrorDto | MailboxChangedDto) {
		super(body.message);
		this.status = status;
		this.code = body.error;
		this.field = 'field' in body ? body.field : undefined;
		this.messages = 'messages' in body ? body.messages : undefined;
	}
}

export interface ViewIndexResult {
	ids: Float64Array;
	cursor: string;
	/** Offline desktop search: older results need a connection. */
	partial: boolean;
}

/** A view that spans every account unless scoped to one. */
export type ScopableView = 'inbox' | `label:${string}` | `search:${string}`;

/** A list view id as sent to `/api/views/{view}/index`. */
export type ViewId = ScopableView | `mailbox:${number}` | `account:${number}/${ScopableView}`;

async function errorOf(resp: Response): Promise<ApiError> {
	let body: ApiErrorDto;
	try {
		body = (await resp.json()) as ApiErrorDto;
	} catch {
		body = { error: 'http_' + resp.status, message: resp.statusText || `HTTP ${resp.status}` };
	}
	return new ApiError(resp.status, body);
}

export class Api {
	readonly transport: ApiTransport;
	/** Called on every 401 so the shell can send the player to the login page. */
	onUnauthorized: (error: ApiError) => void = () => {};
	/** Called when the desktop app could not reach the server for a request. */
	onOffline: (error: ApiError) => void = () => {};
	/** Runs before logout and must settle quickly; its failure never blocks logout. */
	beforeLogout: () => Promise<void> = () => Promise.resolve();

	constructor(transport: ApiTransport) {
		this.transport = transport;
	}

	async #send(path: string, init?: RequestInit): Promise<Response> {
		const resp = await this.transport.request(path, init);
		if (resp.ok) return resp;
		const err = await errorOf(resp);
		if (resp.status === 401 && !path.startsWith('/api/auth/')) this.onUnauthorized(err);
		if (resp.status === 503 && err.code === 'offline') this.onOffline(err);
		throw err;
	}

	async #json<T>(path: string, init?: RequestInit): Promise<T> {
		return (await (await this.#send(path, init)).json()) as T;
	}

	#post<T>(path: string, body?: unknown, method = 'POST', keepalive = false): Promise<T> {
		return this.#json<T>(path, {
			method,
			keepalive,
			headers: body === undefined ? undefined : { 'content-type': 'application/json' },
			body: body === undefined ? undefined : JSON.stringify(body)
		});
	}

	async #empty(path: string, method: string, body?: unknown): Promise<void> {
		await this.#send(path, {
			method,
			headers: body === undefined ? undefined : { 'content-type': 'application/json' },
			body: body === undefined ? undefined : JSON.stringify(body)
		});
	}

	async viewIndex(view: ViewId, signal?: AbortSignal): Promise<ViewIndexResult> {
		const resp = await this.#send(`/api/views/${encodeURIComponent(view)}/index`, { signal });
		const bytes = new Uint8Array(await resp.arrayBuffer());
		return {
			ids: Float64Array.from(decodeIdIndex(bytes)),
			cursor: resp.headers.get(CURSOR_HEADER) ?? '',
			partial: resp.headers.get(PARTIAL_HEADER) === 'offline'
		};
	}

	/** Mail changes after the `<epoch>:<seq>` cursor `since`; a `410` `ApiError` once it is gone. */
	changes(since: string, signal?: AbortSignal): Promise<ChangesDto> {
		return this.#json<ChangesDto>(`/api/changes?since=${encodeURIComponent(since)}`, { signal });
	}

	/** Asks the engine to sync the view's accounts now (`202`, no completion signal). */
	syncView(view: ViewId): Promise<void> {
		return this.#empty(`/api/views/${encodeURIComponent(view)}/sync`, 'POST');
	}

	threads(ids: readonly number[], signal?: AbortSignal): Promise<ThreadsDto> {
		return this.#json<ThreadsDto>(`/api/threads?ids=${ids.join(',')}`, { signal });
	}

	thread(id: number, signal?: AbortSignal): Promise<ThreadDetailDto> {
		return this.#json<ThreadDetailDto>(`/api/threads/${id}`, { signal });
	}

	message(id: number, signal?: AbortSignal): Promise<MessageDto> {
		return this.#json<MessageDto>(`/api/messages/${id}`, { signal });
	}

	invitation(id: number, signal?: AbortSignal): Promise<InvitationDto> {
		return this.#json<InvitationDto>(`/api/messages/${id}/invitation`, { signal });
	}

	async calendars(signal?: AbortSignal): Promise<CalendarDto[]> {
		return (await this.#json<CalendarsDto>('/api/calendars', { signal })).calendars;
	}

	/** Instances overlapping `[from, to)` (Unix seconds); no `calendars` lists every calendar. */
	async calendarEvents(
		from: number,
		to: number,
		calendars: readonly CalendarTargetDto[],
		signal?: AbortSignal
	): Promise<EventInstanceDto[]> {
		const query = new URLSearchParams({ from: String(from), to: String(to) });
		for (const c of calendars) query.append('calendars', `${c.accountId}:${c.calendarHref}`);
		return (await this.#json<CalendarEventsDto>(`/api/calendar/events?${query}`, { signal }))
			.events;
	}

	/** One event as the editor shows it. */
	calendarEvent(
		accountId: number,
		href: string,
		recurrenceId: string | null = null,
		signal?: AbortSignal
	): Promise<EventDetailDto> {
		const query = recurrenceId ? `?${new URLSearchParams({ recurrenceId })}` : '';
		return this.#json<EventDetailDto>(
			`/api/calendar/events/${accountId}/${encodeURIComponent(href)}${query}`,
			{ signal }
		);
	}

	/** Creates, edits, deletes or moves an event. */
	editEvent(request: CalEditDto): Promise<OpDto> {
		return this.#post<OpDto>('/api/calendar/ops', request);
	}

	rsvp(request: CalRsvpDto): Promise<OpDto> {
		return this.#post<OpDto>('/api/calendar/rsvp', request);
	}

	importInvitation(request: CalImportDto): Promise<OpDto> {
		return this.#post<OpDto>('/api/calendar/import', request);
	}

	applyInvitation(request: CalApplyDto): Promise<OpDto> {
		return this.#post<OpDto>('/api/calendar/apply', request);
	}

	/** Always (or no longer) load remote images from `address`. */
	setImageSender(address: string, allow: boolean): Promise<ImageSendersDto> {
		return this.#post<ImageSendersDto>('/api/image-senders', { address, allow });
	}

	mailboxes(): Promise<MailboxDto[]> {
		return this.#json<MailboxDto[]>('/api/mailboxes');
	}

	labels(): Promise<LabelDto[]> {
		return this.#json<LabelDto[]>('/api/labels');
	}

	version(): Promise<VersionDto> {
		return this.#json<VersionDto>('/api/version');
	}

	status(): Promise<StatusDto> {
		return this.#json<StatusDto>('/api/status');
	}

	desktopStatus(): Promise<DesktopStatusDto> {
		return this.#json<DesktopStatusDto>('/api/desktop/status');
	}

	pair(pairing: DesktopPairDto): Promise<DesktopStatusDto> {
		return this.#post<DesktopStatusDto>('/api/desktop/pair', pairing);
	}

	unpair(): Promise<void> {
		return this.#empty('/api/desktop/unpair', 'POST');
	}

	desktopSettings(): Promise<DesktopSettingsDto> {
		return this.#json<DesktopSettingsDto>('/api/desktop/settings');
	}

	updateDesktopSettings(patch: DesktopSettingsPatchDto): Promise<DesktopSettingsDto> {
		return this.#post<DesktopSettingsDto>('/api/desktop/settings', patch, 'PATCH');
	}

	session(): Promise<CurrentAuthDto> {
		return this.#json<CurrentAuthDto>('/api/auth/session');
	}

	login(password: string): Promise<CurrentAuthDto> {
		return this.#post<CurrentAuthDto>('/api/auth/login', { password });
	}

	setup(token: string, password: string): Promise<CurrentAuthDto> {
		return this.#post<CurrentAuthDto>('/api/auth/setup', { token, password });
	}

	async logout(): Promise<void> {
		await this.beforeLogout().catch(() => {});
		return this.#empty('/api/auth/logout', 'POST');
	}

	pushKey(): Promise<PushKeyDto> {
		return this.#json<PushKeyDto>('/api/push/key');
	}

	pushSubscriptions(): Promise<PushSubscriptionDto[]> {
		return this.#json<PushSubscriptionDto[]>('/api/push/subscriptions');
	}

	subscribePush(subscription: PushSubscribeDto): Promise<PushSubscriptionDto> {
		return this.#post<PushSubscriptionDto>('/api/push/subscriptions', subscription);
	}

	updatePushSubscription(
		id: number,
		patch: PushSubscriptionPatchDto
	): Promise<PushSubscriptionDto> {
		return this.#post<PushSubscriptionDto>(`/api/push/subscriptions/${id}`, patch, 'PATCH');
	}

	removePushSubscription(id: number): Promise<void> {
		return this.#empty(`/api/push/subscriptions/${id}`, 'DELETE');
	}

	testPush(id: number): Promise<void> {
		return this.#empty(`/api/push/subscriptions/${id}/test`, 'POST');
	}

	reminderSettings(): Promise<ReminderSettingsDto> {
		return this.#json<ReminderSettingsDto>('/api/reminders/settings');
	}

	updateReminderSettings(patch: ReminderSettingsPatchDto): Promise<ReminderSettingsDto> {
		return this.#post<ReminderSettingsDto>('/api/reminders/settings', patch, 'PATCH');
	}

	folderSettings(): Promise<FolderSettingsDto> {
		return this.#json<FolderSettingsDto>('/api/settings/folders');
	}

	updateFolderSettings(patch: FolderSettingsPatchDto): Promise<FolderSettingsDto> {
		return this.#post<FolderSettingsDto>('/api/settings/folders', patch, 'PATCH');
	}

	passkeyLoginStart(): Promise<PasskeyChallengeDto> {
		return this.#post<PasskeyChallengeDto>('/api/auth/passkey/login/start');
	}

	passkeyLoginFinish(ceremonyId: string, credential: unknown): Promise<CurrentAuthDto> {
		return this.#post<CurrentAuthDto>('/api/auth/passkey/login/finish', { ceremonyId, credential });
	}

	passkeyRegisterStart(name: string): Promise<PasskeyChallengeDto> {
		return this.#post<PasskeyChallengeDto>('/api/auth/passkey/register/start', { name });
	}

	passkeyRegisterFinish(ceremonyId: string, credential: unknown): Promise<PasskeyDto> {
		return this.#post<PasskeyDto>('/api/auth/passkey/register/finish', { ceremonyId, credential });
	}

	async passkeys(): Promise<PasskeyDto[]> {
		return (await this.#json<PasskeysDto>('/api/passkeys')).passkeys;
	}

	removePasskey(id: number): Promise<void> {
		return this.#empty(`/api/passkeys/${id}`, 'DELETE');
	}

	async sessions(): Promise<SessionDto[]> {
		return (await this.#json<SessionsDto>('/api/sessions')).sessions;
	}

	revokeSession(id: string): Promise<void> {
		return this.#empty(`/api/sessions/${encodeURIComponent(id)}`, 'DELETE');
	}

	async devices(): Promise<DeviceDto[]> {
		return (await this.#json<DevicesDto>('/api/devices')).devices;
	}

	revokeDevice(id: number): Promise<void> {
		return this.#empty(`/api/devices/${id}`, 'DELETE');
	}

	startPairing(): Promise<PairingCodeDto> {
		return this.#post<PairingCodeDto>('/api/pairing');
	}

	postOp(op: NewOpDto): Promise<OpDto> {
		return this.#post<OpDto>('/api/ops', op);
	}

	async ops(status: 'pending' | 'failed'): Promise<OpDto[]> {
		return (await this.#json<OpsDto>(`/api/ops?status=${status}`)).ops;
	}

	retryOp(opId: string): Promise<OpDto> {
		return this.#post<OpDto>(`/api/ops/${encodeURIComponent(opId)}/retry`);
	}

	discardOp(opId: string): Promise<void> {
		return this.#empty(`/api/ops/${encodeURIComponent(opId)}`, 'DELETE');
	}

	createLabel(label: NewLabelDto): Promise<LabelDto> {
		return this.#post<LabelDto>('/api/labels', label);
	}

	/** A new name may change the key (`label.key` of the answer); `color: ''` clears it. */
	updateLabel(key: string, change: LabelPatchDto): Promise<LabelChangeDto> {
		return this.#post<LabelChangeDto>(`/api/labels/${encodeURIComponent(key)}`, change, 'PATCH');
	}

	deleteLabel(key: string): Promise<LabelChangeDto> {
		return this.#post<LabelChangeDto>(
			`/api/labels/${encodeURIComponent(key)}`,
			undefined,
			'DELETE'
		);
	}

	async labelJobs(): Promise<LabelJobDto[]> {
		return (await this.#json<LabelJobsDto>('/api/label-jobs')).jobs;
	}

	/**
	 * Hard-deletes a housekeeping folder holding `expectedMessages`; a 409
	 * `changed` carries the current count in `ApiError.messages`.
	 */
	deleteMailbox(id: number, request: DeleteMailboxDto): Promise<FolderJobQueuedDto> {
		return this.#post<FolderJobQueuedDto>(`/api/mailboxes/${id}/delete`, request);
	}

	/** Moves the folder's messages into the label `labelName`, then deletes it. */
	convertMailbox(id: number, request: ConvertMailboxDto): Promise<FolderJobQueuedDto> {
		return this.#post<FolderJobQueuedDto>(`/api/mailboxes/${id}/convert`, request);
	}

	folderJobs(): Promise<FolderJobDto[]> {
		return this.#json<FolderJobDto[]>('/api/folder-jobs');
	}

	async identities(): Promise<IdentityDto[]> {
		return (await this.#json<IdentitiesDto>('/api/identities')).identities;
	}

	createIdentity(identity: NewIdentityDto): Promise<IdentityDto> {
		return this.#post<IdentityDto>('/api/identities', identity);
	}

	/** `signature: ''` clears it. */
	updateIdentity(id: number, change: IdentityPatchDto): Promise<IdentityDto> {
		return this.#post<IdentityDto>(`/api/identities/${id}`, change, 'PATCH');
	}

	deleteIdentity(id: number): Promise<void> {
		return this.#empty(`/api/identities/${id}`, 'DELETE');
	}

	async accounts(): Promise<AccountDto[]> {
		return (await this.#json<AccountsDto>('/api/accounts')).accounts;
	}

	/** `ids` names every account once, in the order to show them. */
	async reorderAccounts(ids: number[]): Promise<AccountDto[]> {
		return (await this.#post<AccountsDto>('/api/accounts/order', { ids }, 'PUT')).accounts;
	}

	createAccount(account: NewAccountDto): Promise<AccountDto> {
		return this.#post<AccountDto>('/api/accounts', account);
	}

	/** Server settings the address's provider publishes; a 404 `ApiError` when there are none. */
	discoverAccount(request: DiscoverRequestDto): Promise<DiscoveredAccountDto> {
		return this.#post<DiscoveredAccountDto>('/api/accounts/discover', request);
	}

	/** Which sign-in providers the server has configured. */
	oauthProviders(): Promise<OauthProvidersDto> {
		return this.#json<OauthProvidersDto>('/api/oauth/providers');
	}

	/** Answers where to send the browser: a new account (`email`) or a reconnect (`accountId`). */
	startGoogleOauth(start: OauthStartDto): Promise<OauthStartedDto> {
		return this.#post<OauthStartedDto>('/api/oauth/google/start', start);
	}

	/** Trades the redirect's `code` and `state` for tokens; creates or repairs the account. */
	finishGoogleOauth(finish: OauthFinishDto): Promise<OauthFinishedDto> {
		return this.#post<OauthFinishedDto>('/api/oauth/google/finish', finish);
	}

	/** Connects with unsaved settings; nothing is stored. */
	testNewAccount(account: NewAccountDto): Promise<AccountTestDto> {
		return this.#post<AccountTestDto>('/api/accounts/test', account);
	}

	/** Connects with `change` applied over the stored settings; nothing is stored. */
	testAccount(id: number, change: AccountPatchDto): Promise<AccountTestDto> {
		return this.#post<AccountTestDto>(`/api/accounts/${id}/test`, change);
	}

	updateAccount(id: number, change: AccountPatchDto): Promise<AccountDto> {
		return this.#post<AccountDto>(`/api/accounts/${id}`, change, 'PATCH');
	}

	deleteAccount(id: number): Promise<void> {
		return this.#empty(`/api/accounts/${id}`, 'DELETE');
	}

	caldavSettings(accountId: number): Promise<CaldavSettingsDto> {
		return this.#json<CaldavSettingsDto>(`/api/accounts/${accountId}/caldav`);
	}

	saveCaldavSettings(accountId: number, input: CaldavSettingsInputDto): Promise<CaldavSettingsDto> {
		return this.#post<CaldavSettingsDto>(`/api/accounts/${accountId}/caldav`, input, 'PUT');
	}

	discoverCaldav(accountId: number): Promise<CaldavDiscoveryDto> {
		return this.#post<CaldavDiscoveryDto>(`/api/accounts/${accountId}/caldav/discover`);
	}

	confirmCaldavHost(accountId: number, host: string): Promise<CaldavDiscoveryDto> {
		return this.#post<CaldavDiscoveryDto>(`/api/accounts/${accountId}/caldav/confirm-host`, {
			host
		} satisfies ConfirmHostDto);
	}

	updateCalendar(change: CalendarPatchDto): Promise<CalendarDto> {
		return this.#post<CalendarDto>('/api/calendars', change, 'PATCH');
	}

	/**
	 * Sorted by name; `q` filters by name, email, organization or phone.
	 * Every address book's contacts, hidden ones included.
	 */
	contacts(q = '', signal?: AbortSignal): Promise<ContactsDto> {
		const query = q ? `?${new URLSearchParams({ q })}` : '';
		return this.#json<ContactsDto>(`/api/contacts${query}`, { signal });
	}

	/** Queues the create; the contact shows `pending` with a negative id until it lands. */
	createContact(contact: NewContactDto): Promise<ContactWriteDto> {
		return this.#post<ContactWriteDto>('/api/contacts', contact);
	}

	/** Absent fields stay, `''` clears a text field, a list replaces the stored one. */
	updateContact(id: number, change: ContactPatchDto): Promise<ContactWriteDto> {
		return this.#post<ContactWriteDto>(`/api/contacts/${id}`, change, 'PATCH');
	}

	/** `keepalive` lets the delete finish while the page unloads. */
	deleteContact(id: number, opId: string, keepalive = false): Promise<ContactWriteDto> {
		const query = new URLSearchParams({ opId });
		return this.#post<ContactWriteDto>(
			`/api/contacts/${id}?${query}`,
			undefined,
			'DELETE',
			keepalive
		);
	}

	async addressBooks(): Promise<AddressBookDto[]> {
		return (await this.#json<AddressBooksDto>('/api/addressbooks')).addressbooks;
	}

	updateAddressBook(change: AddressBookPatchDto): Promise<AddressBookDto> {
		return this.#post<AddressBookDto>('/api/addressbooks', change, 'PATCH');
	}

	carddavSettings(accountId: number): Promise<CarddavSettingsDto> {
		return this.#json<CarddavSettingsDto>(`/api/accounts/${accountId}/carddav`);
	}

	saveCarddavSettings(
		accountId: number,
		input: CarddavSettingsInputDto
	): Promise<CarddavSettingsDto> {
		return this.#post<CarddavSettingsDto>(`/api/accounts/${accountId}/carddav`, input, 'PUT');
	}

	discoverCarddav(accountId: number): Promise<CarddavDiscoveryDto> {
		return this.#post<CarddavDiscoveryDto>(`/api/accounts/${accountId}/carddav/discover`);
	}

	confirmCarddavHost(accountId: number, host: string): Promise<CarddavDiscoveryDto> {
		return this.#post<CarddavDiscoveryDto>(`/api/accounts/${accountId}/carddav/confirm-host`, {
			host
		} satisfies ConfirmHostDto);
	}

	/** Recipient suggestions: contacts first, then frequent recent correspondents. */
	async suggestContacts(
		q: string,
		limit: number,
		signal?: AbortSignal
	): Promise<ContactSuggestionDto[]> {
		const query = new URLSearchParams({ q, limit: String(limit) });
		return (await this.#json<ContactSuggestionsDto>(`/api/contacts/suggest?${query}`, { signal }))
			.suggestions;
	}

	/** Queues a create or update per card; `target` picks the address book of new contacts. */
	importContacts(
		vcf: string,
		target: Pick<ContactImportDto, 'accountId' | 'addressbookHref'> = {}
	): Promise<ContactImportResultDto> {
		return this.#post<ContactImportResultDto>('/api/contacts/import', {
			vcf,
			...target
		} satisfies ContactImportDto);
	}

	/** Every contact as a vCard 3.0 file. */
	async exportContacts(): Promise<Blob> {
		return (await this.#send('/api/contacts/export')).blob();
	}

	exportLabels(): Promise<LabelExportDto> {
		return this.#json<LabelExportDto>('/api/labels/export');
	}

	importLabels(labels: LabelExportDto): Promise<LabelImportResultDto> {
		return this.#post<LabelImportResultDto>('/api/labels/import', labels);
	}

	/** Multipart upload (field `file`) with progress; `fetch` cannot report upload progress. */
	uploadAttachment(
		file: File,
		onProgress: (loaded: number, total: number) => void,
		signal?: AbortSignal
	): Promise<AttachmentDto> {
		return new Promise((resolve, reject) => {
			const xhr = new XMLHttpRequest();
			xhr.open('POST', '/api/attachments');
			xhr.setRequestHeader(CSRF_HEADER, CSRF_VALUE);
			xhr.responseType = 'json';
			xhr.upload.onprogress = (e) => onProgress(e.loaded, e.lengthComputable ? e.total : file.size);
			xhr.onload = () => {
				const body = xhr.response as AttachmentDto | ApiErrorDto | null;
				if (xhr.status >= 200 && xhr.status < 300 && body) return resolve(body as AttachmentDto);
				const error =
					body && 'error' in body
						? body
						: { error: 'http_' + xhr.status, message: xhr.statusText || `HTTP ${xhr.status}` };
				const err = new ApiError(xhr.status, error);
				if (xhr.status === 401) this.onUnauthorized(err);
				reject(err);
			};
			xhr.onerror = () => reject(new TypeError('network error'));
			xhr.onabort = () => reject(new DOMException('aborted', 'AbortError'));
			signal?.addEventListener('abort', () => xhr.abort(), { once: true });
			const form = new FormData();
			form.append('file', file, file.name);
			xhr.send(form);
		});
	}

	removeAttachment(id: string): Promise<void> {
		return this.#empty(`/api/attachments/${encodeURIComponent(id)}`, 'DELETE');
	}

	/** `keepalive` lets the save finish while the page unloads. */
	createDraft(draft: DraftInputDto, keepalive = false): Promise<DraftDto> {
		return this.#post<DraftDto>('/api/drafts', draft, 'POST', keepalive);
	}

	updateDraft(id: number, draft: DraftInputDto, keepalive = false): Promise<DraftDto> {
		return this.#post<DraftDto>(`/api/drafts/${id}`, draft, 'PUT', keepalive);
	}

	draft(id: number): Promise<DraftDto> {
		return this.#json<DraftDto>(`/api/drafts/${id}`);
	}

	deleteDraft(id: number): Promise<void> {
		return this.#empty(`/api/drafts/${id}`, 'DELETE');
	}

	send(body: SendDto): Promise<SendStatusDto> {
		return this.#post<SendStatusDto>('/api/send', body);
	}

	async outbox(): Promise<OutboxItemDto[]> {
		return (await this.#json<OutboxDto>('/api/outbox')).items;
	}

	cancelOutbox(id: number): Promise<OutboxItemDto> {
		return this.#post<OutboxItemDto>(`/api/outbox/${id}`, undefined, 'DELETE');
	}

	retryOutbox(id: number): Promise<OutboxItemDto> {
		return this.#post<OutboxItemDto>(`/api/outbox/${id}/retry`);
	}

	replyDraft(messageId: number, mode: ReplyMode): Promise<ReplyDraftDto> {
		return this.#json<ReplyDraftDto>(`/api/messages/${messageId}/reply?mode=${mode}`);
	}
}

export function renderUrl(messageId: number, images: boolean): string {
	return `/api/messages/${messageId}/render?images=${images ? 1 : 0}`;
}

export function downloadUrl(partUrl: string): string {
	return partUrl + (partUrl.includes('?') ? '&' : '?') + 'download=1';
}
