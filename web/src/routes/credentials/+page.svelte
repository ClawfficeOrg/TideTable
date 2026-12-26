<script>
  import { onMount } from 'svelte';

  let inventory;
  let principal = '';
  let selected = [];
  let write = false;
  let days = 90;
  let agentName = '';
  let project = '';
  let busy = false;
  let error = '';
  let notice = '';
  let token = '';

  $: grants = inventory?.grants[principal] ?? {};
  $: writable = selected.length > 0 && selected.every(slug => grants[slug]);
  $: if (!writable) write = false;

  async function request(body) {
    const response = await fetch('/api/credentials', {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body)
    });
    if (response.status === 401) throw new Error('Session unavailable. Sign in again.');
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || 'Credential request refused');
    return result;
  }

  async function refresh() {
    inventory = await request({ action: 'list' });
    principal = inventory.actor;
    selected = [];
  }

  onMount(() => { refresh().catch(e => error = e.message); });

  async function act(action, fields) {
    if (busy || token) return;
    if (['rotate', 'revoke'].includes(action) &&
        !confirm('This immediately invalidates tk_' + fields.prefix + '. Continue?')) return;
    busy = true;
    notice = error = '';
    try {
      const result = await request({ action, ...fields });
      token = result.token || '';
      if (action === 'grant-agent') notice = 'Agent access granted. Select the agent below to issue a token.';
      if (action === 'revoke') notice = 'Credential revoked.';
      await refresh();
      if (action === 'grant-agent') {
        principal = 'agent:' + fields.name;
        selected = [fields.project];
        agentName = project = '';
      }
    } catch (e) {
      error = e.message;
    } finally {
      busy = false;
    }
  }
</script>

<svelte:head><title>Credentials · TideTable</title></svelte:head>
<main>
  <h1>Credentials</h1>
  <p>Use a separate token for each CLI or runner. Project access follows current memberships.</p>
  {#if error}<p role="alert">{error}</p>{/if}
  {#if notice}<p role="status">{notice}</p>{/if}
  {#if token}
    <section class="secret" role="status">
      <h2>Save your token now</h2>
      <p>Store it as <code>TIDETABLE_TOKEN</code>. You won’t be able to view it again.</p>
      <input aria-label="New token" type="text" readonly value={token} autocomplete="off" />
      <button on:click={() => token = ''}>I saved it</button>
    </section>
  {:else if inventory}
    <fieldset disabled={busy}>
      {#if inventory.admin}
        <h2>Service agents</h2>
        <p>Use an existing name to add a project to the same identity. Remove grants in <a href="/access">Access</a>.</p>
        <form on:submit|preventDefault={() => act('grant-agent', { name: agentName, project })}>
          <label>Agent name<input required maxlength="48" placeholder="build-runner"
            pattern={'[a-z0-9][a-z0-9_\\-]{0,47}'} bind:value={agentName} /></label>
          <label>Project<select required bind:value={project}>
            <option value="">Choose a project</option>
            {#each inventory.projects as slug}<option value={slug}>{slug}</option>{/each}
          </select></label>
          <button>Grant agent access</button>
        </form>
      {/if}

      <h2>Issue a token</h2>
      <form on:submit|preventDefault={() => act('issue', {
        principal, slugs: selected, scopes: write ? ['read', 'write'] : ['read'], days
      })}>
        <label>Issue for<select bind:value={principal} on:change={() => selected = []}>
          {#each Object.keys(inventory.grants) as id}
            <option value={id}>{id === inventory.actor ? 'My account' : id}</option>
          {/each}
        </select></label>
        <label>Days until expiry<input type="number" min="1" max="365" bind:value={days} required /></label>
        <div class="projects">
          {#each Object.keys(grants) as slug}
            <label><input type="checkbox" value={slug} bind:group={selected} />
              {slug}{grants[slug] ? '' : ' (read only)'}</label>
          {:else}
            <p>No project grants for this account.</p>
          {/each}
        </div>
        <label class="inline"><input type="checkbox" disabled={!writable} bind:checked={write} /> Allow writes</label>
        <button disabled={!selected.length}>Issue token</button>
      </form>

      <h2>Issued tokens</h2>
      <p>Rotation preserves the identity, projects and scopes and uses the expiry period above.</p>
      {#each inventory.credentials as item}
        <div class="row">
          <div>
            <strong>{item.principal === inventory.actor ? 'My account' : item.principal || 'Legacy token'}</strong>
            <p><code>tk_{item.prefix}</code> · {item.slugs.join(', ')} · {item.scopes.join(', ')}</p>
            <small>{item.expires_at ? 'Expires ' + item.expires_at : 'No expiry'}</small>
          </div>
          {#if item.principal === inventory.actor || item.principal?.startsWith('agent:')}
            <button on:click={() => act('rotate', { prefix: item.prefix, days })}>Rotate</button>
          {/if}
          <button on:click={() => act('revoke', { prefix: item.prefix })}>Revoke</button>
        </div>
      {:else}
        <p>No tokens issued.</p>
      {/each}
    </fieldset>
  {:else if !error}
    <p>Loading credentials…</p>
  {/if}
</main>

<style>
  main { max-width: 58rem; margin: 2rem auto; padding: 0 1rem; color: #163734; font: 1rem/1.5 system-ui; }
  fieldset { border: 0; padding: 0; min-width: 0; }
  form, .row, .projects { display: flex; align-items: center; flex-wrap: wrap; gap: 1rem; }
  form, .secret { background: #eff6f5; border-radius: .5rem; padding: 1rem; align-items: end; }
  .row { border-bottom: 1px solid #d7e5e3; padding: .8rem 0; overflow-wrap: anywhere; }
  .row div { margin-right: auto; }
  .row p { margin: .25rem 0; }
  .projects { flex-basis: 100%; }
  label { display: grid; gap: .25rem; max-width: 100%; }
  .projects label, .inline { display: flex; align-items: center; }
  input, select, button { border: 1px solid #91afac; padding: .6rem; border-radius: .35rem; min-width: 0; }
  button { background: #125459; color: white; cursor: pointer; }
  button:disabled { opacity: .5; cursor: default; }
  .secret input { font: 1rem monospace; width: 100%; box-sizing: border-box; margin-bottom: 1rem; }
  [role=alert] { color: #952c19; }
</style>
