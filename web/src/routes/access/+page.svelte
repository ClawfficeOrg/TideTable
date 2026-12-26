<script>
  import { onMount } from 'svelte';
  let state;
  let busy = false;
  let error = '';
  let notice = '';
  let accountId = '';
  let name = '';
  let team = '';

  function label(id) {
    const person = state.users.find(u => u.id === id);
    return person ? person.name + ' · ' + id.slice(0, 8) : id;
  }

  async function load() {
    const response = await fetch('/api/admin/access');
    if (response.status === 403) {
      state = { mode: 'private' };
      return;
    }
    if (!response.ok) throw new Error('Access unavailable. Check your account or sign in again.');
    state = await response.json();
  }

  onMount(() => { load().catch(e => error = e.message); });

  async function change(action, fields = {}) {
    if (busy) return;
    if (['delete-team', 'disable', 'demote', 'promote', 'revoke'].includes(action) &&
        !confirm(action + ' · ' + label(fields.target) + (fields.project ? ' · ' + fields.project : '') + '?')) return;
    busy = true;
    error = notice = '';
    try {
      const response = await fetch('/api/admin/access', {
        method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ action, ...fields })
      });
      if (!response.ok) throw new Error((await response.json()).error || 'Change refused');
      if (action === 'accept') { window.location.assign('/'); return; }
      if (action === 'invite') { accountId = name = ''; }
      if (action === 'create-team') team = '';
      notice = action === 'invite' ? 'Invitation ready. Ask the user to open Access to accept.' : 'Saved.';
      await load();
    } catch (e) {
      error = e.message;
    } finally {
      busy = false;
    }
  }

  function submit(action, event) {
    return change(action, Object.fromEntries(new FormData(event.currentTarget)));
  }
</script>

<svelte:head><title>Access · TideTable</title></svelte:head>
<main>
  <h1>Access</h1>
  {#if error}<p role="alert">{error}</p>{/if}
  {#if notice}<p role="status">{notice}</p>{/if}
  {#if state?.mode === 'private'}
    <p>Only administrators can manage access. Send your account ID from the menu above to an administrator, then return here to accept an invitation.</p>
  {:else if state?.mode === 'bootstrap'}
    <h2>Set up the first administrator</h2>
    <form on:submit|preventDefault={e => submit('bootstrap', e)}>
      <label>Your name<input name="name" maxlength="80" required /></label>
      <button disabled={busy}>Become administrator</button>
    </form>
  {:else if state?.mode === 'accept'}
    <p>You have an invitation to this TideTable hub.</p>
    <button disabled={busy} on:click={() => change('accept')}>Accept invitation</button>
  {:else if state?.mode === 'admin'}
    <fieldset disabled={busy}>
      <section>
        <h2>People</h2>
        <form on:submit|preventDefault={e => submit('invite', e)}>
          <label>Name<input name="name" bind:value={name} maxlength="80" required /></label>
          <label>Account ID<input name="target" bind:value={accountId} pattern={'[a-f0-9]{64}'} required /></label>
          <button>Invite</button>
        </form>
        {#each state.users as person}
          <div class="row">
            <details><summary>{label(person.id)} {person.id === state.actor ? '(you)' : ''}</summary><code>{person.id}</code></details>
            <span>{person.admin ? 'Admin' : person.status}</span>
            {#if person.status === 'active'}
              <button on:click={() => change(person.admin ? 'demote' : 'promote', { target: person.id })}>
                {person.admin ? 'Remove admin' : 'Make admin'}
              </button>
            {/if}
            <button on:click={() => change(person.status === 'disabled' ? 'enable' : 'disable', { target: person.id })}>
              {person.status === 'disabled' ? 'Reinvite' : 'Disable'}
            </button>
          </div>
        {/each}
      </section>
      <section>
        <h2>Teams</h2>
        <form on:submit|preventDefault={e => submit('create-team', e)}>
          <label>Team name<input name="target" bind:value={team} maxlength="48" required /></label>
          <button>Create team</button>
        </form>
        {#each state.teams as group}
          <div class="row"><strong>{group}</strong>
            <button on:click={() => change('delete-team', { target: group })}>Delete team</button>
          </div>
          {#each state.members.filter(m => m.team === group) as member}
            <div class="row">{label(member.user)}
              <button on:click={() => change('leave', { team: group, target: member.user })}>Remove</button>
            </div>
          {/each}
          <form on:submit|preventDefault={e => submit('join', e)}>
            <input type="hidden" name="team" value={group} />
            <label>Person<select name="target" required>
              <option value="">Choose a person</option>
              {#each state.users.filter(u => u.status !== 'disabled') as person}
                <option value={person.id}>{label(person.id)}</option>
              {/each}
            </select></label>
            <button>Add member</button>
          </form>
        {/each}
      </section>
      <section>
        <h2>Project roles</h2>
        <p>Each person inherits all team roles alongside their direct role. The dashboard currently provides read access for all three roles.</p>
        <form on:submit|preventDefault={e => submit('grant', e)}>
          <label>Person or team<select name="target" required>
            <option value="">Choose a person or team</option>
            {#each state.users as person}<option value={person.id}>{label(person.id)}</option>{/each}
            {#each state.teams as group}<option value={group}>Team · {group}</option>{/each}
          </select></label>
          <label>Project<select name="project" required>
            <option value="">Choose a project</option>
            {#each state.projects as project}<option>{project}</option>{/each}
          </select></label>
          <label>Role<select name="role">{#each state.roles as role}<option>{role}</option>{/each}</select></label>
          <button>Set role</button>
        </form>
        {#each state.grants as grant}
          <div class="row">{label(grant.target)} <strong>{grant.project}</strong> {grant.role}
            <button on:click={() => change('revoke', grant)}>Revoke</button>
          </div>
        {/each}
      </section>
      <section>
        <h2>Recent changes</h2>
        {#each state.audit as entry}
          <div class="row"><small>{entry.at}</small> {label(entry.actor)} <strong>{entry.action}</strong>
            {label(entry.target)} {entry.project} {entry.detail}</div>
        {/each}
      </section>
    </fieldset>
  {:else if !error}
    <p>Checking access…</p>
  {/if}
</main>

<style>
  main { max-width: 62rem; margin: 2rem auto; padding: 0 1rem; color: #163734; font: 1rem/1.5 system-ui; }
  fieldset { border: none; margin: 0; padding: 0; min-width: 0; }
  section { margin-bottom: 2rem; }
  form, .row { display: flex; align-items: center; gap: .8rem; flex-wrap: wrap; padding: .75rem; }
  form { background: #eff6f5; align-items: end; border-radius: .5rem; }
  .row { border-bottom: 1px solid #d7e5e3; overflow-wrap: anywhere; }
  .row button:first-of-type { margin-left: auto; }
  label { display: grid; gap: .25rem; max-width: 100%; font-size: .9rem; }
  input, select, button { border: 1px solid #91afac; padding: .55rem; border-radius: .35rem; min-width: 0; }
  button, summary { cursor: pointer; }
  button { background: white; color: #125459; }
  form button, main > button { background: #125459; color: white; }
  [role=alert] { color: #952c19; }
  [role=status], [role=alert] { position: sticky; top: 0; background: #fff; padding: .5rem; }
</style>
