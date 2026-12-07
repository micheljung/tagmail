/** What the header's search field searches: the section the page belongs to. */
export type SearchScope = 'mail' | 'contacts' | 'calendar' | 'settings';

export function scopeOf(pathname: string): SearchScope {
	const section = /^\/(contacts|calendar|settings)(\/|$)/.exec(pathname)?.[1];
	return (section as SearchScope | undefined) ?? 'mail';
}

/**
 * The header field's text for the sections that filter in place; mail
 * searches by navigating to `/search?q=`, so its query lives in the URL.
 */
class HeaderSearch {
	contacts = $state('');
	calendar = $state('');
	settings = $state('');
	/** The open page's results take focus on ArrowDown or Enter; false when there are none. */
	focusResults: (() => boolean) | null = null;

	reset(): void {
		this.contacts = '';
		this.calendar = '';
		this.settings = '';
	}
}

export const headerSearch = new HeaderSearch();
