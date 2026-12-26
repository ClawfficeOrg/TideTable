import { env } from '$env/dynamic/private';
import { createDashboard } from '$lib/server/dashboard.js';

let dashboard;
export async function handle(input) {
  dashboard ??= createDashboard(env).catch(() => {
    dashboard = undefined;
    throw new Error('Dashboard initialization failed. Check identity providers and database configuration.');
  });
  return (await dashboard)(input);
}
