import { expect, test } from '@playwright/test';
import { signIn } from './helpers';

test('accounts can be reordered and keep the order', async ({ page }) => {
	await signIn(page);
	const resp = await page.request.post('/__mock/scenario', { data: { name: 'multi' } });
	expect(resp.ok()).toBe(true);
	await page.goto('/settings/accounts');
	const rows = page.locator('li[data-account] strong');
	await expect(rows.nth(1)).toBeVisible();
	const before = await rows.allTextContents();

	const down = page.getByRole('button', { name: `Move ${before[0]} down` });
	await down.click();
	const swapped = [before[1], before[0], ...before.slice(2)];
	await expect(rows).toHaveText(swapped);
	await expect(down).toBeFocused();

	await page.reload();
	await expect(rows).toHaveText(swapped);
	await expect(page.getByRole('button', { name: `Move ${swapped[0]} up` })).toHaveAttribute(
		'aria-disabled',
		'true'
	);
});
