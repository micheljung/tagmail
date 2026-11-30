import { parseCallback } from '#lib/ui/oauth.ts';
import type { PageLoad } from './$types';

export const load: PageLoad = ({ url }) => ({ params: parseCallback(url.searchParams) });
