<script>
  import { page } from '$app/stores';
  export let data;
</script>

<svelte:head><title>Sign in · TideTable</title></svelte:head>
<main>
  <h1>TideTable</h1>
  <p>Sign in to see your projects and live agent activity.</p>
  {#if $page.url.searchParams.has('error')}
    <p role="alert">Sign-in failed. Please try again.</p>
  {/if}
  {#if data.providers.oidc}
    <form method="POST" action="/login"><button>Sign in with Authentik</button></form>
  {/if}
  {#if data.providers.poolUrl}
    <form method="POST" action="/login/tidepool">
      <h2>Tidepool operator</h2>
      <small>Credentials are verified by {data.providers.poolUrl}.</small>
      <label>Email<input name="email" type="email" autocomplete="username" maxlength="320" required /></label>
      <label>Password<input name="password" type="password" autocomplete="current-password" maxlength="1024" required /></label>
      <button>Sign in with Tidepool</button>
    </form>
  {/if}
</main>

<style>
  main { max-width: 24rem; margin: 15vh auto; padding: 2rem; font: 1rem/1.5 system-ui; }
  label, input { display: block; margin: .5rem 0; }
  input { width: 100%; box-sizing: border-box; padding: .65rem; }
  form + form { border-top: 1px solid #ccd6d5; margin-top: 2rem; }
  button { color: white; background: #125459; padding: .8rem 1.2rem; border: 0; border-radius: .4rem; cursor: pointer; }
</style>
