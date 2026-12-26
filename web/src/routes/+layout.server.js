export function load({ locals }) {
  return { viewer: locals.viewer ?? null };
}
