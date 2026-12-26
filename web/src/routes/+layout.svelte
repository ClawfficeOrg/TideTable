<script>
  export let data;
</script>

{#if data.viewer}
  <header>
    <a href="/">Projects</a>
    <a href="/access">Access</a>
    <a href="/credentials">Credentials</a>
    <details>
      <summary>{data.viewer.name}</summary>
      <p>Account ID</p>
      <code>{data.viewer.id}</code>
    </details>
    <form method="POST" action="/logout"><button>Sign out</button></form>
  </header>
{/if}
<slot />

<style>
  header { display: flex; align-items: baseline; justify-content: flex-end; gap: 1rem;
    padding: .75rem 1rem; font: .9rem system-ui; border-bottom: 1px solid #ddd; }
  a { color: #125459; }
  header { flex-wrap: wrap; }
  details { max-width: min(28rem, 65vw); overflow-wrap: anywhere; }
  p { margin-bottom: .25rem; }
  summary, button { cursor: pointer; }
  button { padding: .45rem .75rem; border: 1px solid #125459; border-radius: .35rem;
    background: white; color: #125459; }
</style>
