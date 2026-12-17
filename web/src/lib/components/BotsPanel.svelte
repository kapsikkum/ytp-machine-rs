<script lang="ts">
  import { onMount } from 'svelte';
  import { api, errorText } from '#lib/api.ts';
  import { can } from '#lib/auth.ts';
  import { formatDate } from '#lib/store.ts';
  import type { BotsConfig, BotsResponse, BotStatus } from '#lib/types.ts';

  type Platform = 'matrix' | 'discord';

  let data = $state<BotsResponse | null>(null);
  let loading = $state(true);
  let refreshing = $state(false);
  let saving = $state(false);
  let busyAction = $state<string | null>(null);
  let error = $state('');
  let notice = $state('');
  let dirty = $state(false);

  // Shared settings
  let serviceUser = $state('bot');
  let defaultRole = $state('creator');
  let sharedPrefix = $state('!');
  let mvMaxSeconds = $state(60);
  let publicUrl = $state('');

  // Matrix settings
  let mxEnabled = $state(false);
  let mxHomeserver = $state('');
  let mxUser = $state('');
  let mxPassword = $state('');
  let mxClearPassword = $state(false);
  let mxToken = $state('');
  let mxClearToken = $state(false);
  let mxDeviceName = $state('ytp-machine');
  let mxPrefix = $state('!');
  let mxRooms = $state('');
  let mxUsers = $state('');
  let mxAdmins = $state('');
  let mxCooldownSecs = $state(0);

  // Discord settings
  let dcEnabled = $state(false);
  let dcToken = $state('');
  let dcClearToken = $state(false);
  let dcPrefix = $state('!');
  let dcPrefixCommands = $state(false);
  let dcMessageContent = $state(false);
  let dcUserInstall = $state(true);
  let dcGuilds = $state('');
  let dcChannels = $state('');
  let dcUsers = $state('');
  let dcRoles = $state('');

  const joinList = (items?: (string | number)[]) => (items ?? []).join(', ');

  function splitStrings(raw: string): string[] {
    return raw
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
  }

  function splitNumbers(raw: string): number[] {
    return raw
      .split(',')
      .map((s) => s.trim())
      .filter((s) => /^\d+$/.test(s))
      .map((s) => Number(s))
      .filter((n) => Number.isFinite(n));
  }

  function hydrate(cfg: BotsConfig) {
    serviceUser = cfg.service_user ?? 'bot';
    defaultRole = cfg.default_role ?? 'creator';
    sharedPrefix = cfg.prefix ?? '!';
    mvMaxSeconds = cfg.mv_max_seconds ?? 60;
    publicUrl = cfg.public_url ?? '';

    mxEnabled = cfg.matrix.enabled;
    mxHomeserver = cfg.matrix.homeserver ?? '';
    mxUser = cfg.matrix.user ?? '';
    mxDeviceName = cfg.matrix.device_name ?? 'ytp-machine';
    mxPrefix = cfg.matrix.prefix ?? '!';
    mxRooms = joinList(cfg.matrix.rooms);
    mxUsers = joinList(cfg.matrix.users);
    mxAdmins = joinList(cfg.matrix.admins);
    mxCooldownSecs = cfg.matrix.cooldown_secs ?? 0;
    mxPassword = '';
    mxClearPassword = false;
    mxToken = '';
    mxClearToken = false;

    dcEnabled = cfg.discord.enabled;
    dcPrefix = cfg.discord.prefix ?? '!';
    dcPrefixCommands = cfg.discord.prefix_commands;
    dcMessageContent = cfg.discord.message_content;
    dcUserInstall = cfg.discord.user_install ?? true;
    dcGuilds = joinList(cfg.discord.guilds);
    dcChannels = joinList(cfg.discord.channels);
    dcUsers = joinList(cfg.discord.users);
    dcRoles = joinList(cfg.discord.roles);
    dcToken = '';
    dcClearToken = false;

    dirty = false;
  }

  async function refreshStatus(manual = false) {
    if (manual) refreshing = true;
    try {
      const res = await api.admin.bots();
      data = res;
      if (res.config && !dirty) hydrate(res.config);
      error = '';
    } catch (e) {
      if (manual || !data) error = errorText(e);
    } finally {
      loading = false;
      refreshing = false;
    }
  }

  async function saveConfig(e: SubmitEvent) {
    e.preventDefault();
    saving = true;
    error = '';
    notice = '';
    try {
      const matrix: Record<string, unknown> = {
        enabled: mxEnabled,
        homeserver: mxHomeserver.trim(),
        user: mxUser.trim(),
        device_name: mxDeviceName.trim(),
        prefix: mxPrefix.trim(),
        rooms: splitStrings(mxRooms),
        users: splitStrings(mxUsers),
        admins: splitStrings(mxAdmins),
        cooldown_secs: Math.max(0, Number(mxCooldownSecs) || 0),
        clear_password: mxClearPassword,
        clear_token: mxClearToken
      };
      if (!mxClearPassword && mxPassword) matrix.password = mxPassword;
      if (!mxClearToken && mxToken) matrix.token = mxToken;

      const discord: Record<string, unknown> = {
        enabled: dcEnabled,
        prefix: dcPrefix.trim(),
        prefix_commands: dcPrefixCommands,
        message_content: dcMessageContent,
        user_install: dcUserInstall,
        guilds: splitNumbers(dcGuilds),
        channels: splitNumbers(dcChannels),
        users: splitNumbers(dcUsers),
        roles: splitStrings(dcRoles),
        clear_token: dcClearToken
      };
      if (!dcClearToken && dcToken) discord.token = dcToken;

      const res = await api.admin.saveBotsConfig({
        service_user: serviceUser.trim(),
        default_role: defaultRole.trim(),
        prefix: sharedPrefix.trim(),
        mv_max_seconds: Math.max(1, Number(mvMaxSeconds) || 60),
        public_url: publicUrl.trim() || null,
        apply: true,
        matrix,
        discord
      });
      data = res;
      if (res.config) hydrate(res.config);
      notice = 'Configuration saved and applied.';
    } catch (e) {
      error = errorText(e);
    } finally {
      saving = false;
    }
  }

  async function doBotAction(platform: Platform, action: 'start' | 'stop' | 'restart') {
    busyAction = `${platform}:${action}`;
    error = '';
    notice = '';
    try {
      const res = await api.admin.botAction(platform, action);
      data = res;
      if (res.config && !dirty) hydrate(res.config);
    } catch (e) {
      error = errorText(e);
    } finally {
      busyAction = null;
    }
  }

  async function ensureUser() {
    busyAction = 'service-user';
    error = '';
    notice = '';
    try {
      const res = await api.admin.ensureBotUser();
      data = res;
      if (res.config && !dirty) hydrate(res.config);
      notice = 'Bot service user is ready.';
    } catch (e) {
      error = errorText(e);
    } finally {
      busyAction = null;
    }
  }

  function markDirty() {
    dirty = true;
    notice = '';
  }

  function statusOf(platform: Platform): BotStatus | undefined {
    return data?.bots.find((b) => b.platform === platform);
  }

  function statePill(b: BotStatus | undefined): { label: string; cls: '' | 'good' | 'warn' | 'bad' } {
    if (!b || !b.enabled) return { label: 'disabled', cls: '' };
    if (b.connected) return { label: 'connected', cls: 'good' };
    if (b.running) return { label: 'connecting', cls: 'warn' };
    return { label: 'stopped', cls: 'bad' };
  }

  const detailLine = (d: Record<string, unknown>) =>
    Object.entries(d)
      .map(([k, v]) => `${k}: ${typeof v === 'string' ? v : JSON.stringify(v)}`)
      .join(' · ');

  const serviceUserName = $derived(data?.service_user ?? data?.config?.service_user ?? serviceUser);
  const serviceState = $derived(data?.service_user_state);
  const mxStatus = $derived(statusOf('matrix'));
  const dcStatus = $derived(statusOf('discord'));
  const mxPill = $derived(statePill(mxStatus));
  const dcPill = $derived(statePill(dcStatus));

  onMount(() => {
    void refreshStatus(false);
    const timer = setInterval(() => {
      if (!saving && !busyAction) void refreshStatus(false);
    }, 8000);
    return () => clearInterval(timer);
  });
</script>

<form class="stack" onsubmit={saveConfig}>
  <section class="panel">
    <div class="head">
      <h2>bots</h2>
      {#if dirty}<span class="tag warn">unsaved changes</span>{/if}
      <button type="button" onclick={() => refreshStatus(true)} disabled={loading || refreshing}>
        ⟲ refresh status
      </button>
      <button class="primary" type="submit" disabled={loading || saving || busyAction !== null}>
        {saving ? 'saving…' : 'save & apply'}
      </button>
    </div>

    {#if error}<p class="err msg" role="alert">{error}</p>{/if}
    {#if notice}<p class="ok msg">{notice}</p>{/if}

    {#if loading}
      <p class="hint">reading bot configuration…</p>
    {:else if data}
      <div class="svc">
        <span class="k">service user</span>
        <code>{serviceUserName || 'none'}</code>
        {#if serviceState}
          {#if !serviceState.exists}
            <span class="tag bad">missing</span>
          {:else if serviceState.disabled}
            <span class="tag warn">disabled</span>
          {:else}
            <span class="tag good">ready</span>
          {/if}
          {#each serviceState.roles as r (r)}
            <span class="tag">{r}</span>
          {/each}
          {#if (!serviceState.exists || serviceState.disabled) && $can('users.manage')}
            <button
              type="button"
              class="primary sm"
              onclick={ensureUser}
              disabled={busyAction !== null}
            >
              {busyAction === 'service-user' ? 'working…' : 'create / enable bot user'}
            </button>
          {/if}
        {/if}
      </div>
    {/if}
  </section>

  {#if !loading && data}
    <section class="panel">
      <h2>shared settings</h2>
      <div class="grid">
        <label>
          <span>service user</span>
          <input type="text" bind:value={serviceUser} oninput={markDirty} autocomplete="off" />
        </label>
        <label>
          <span>default role</span>
          <input
            type="text"
            bind:value={defaultRole}
            oninput={markDirty}
            placeholder="inherit bot user's roles"
            autocomplete="off"
          />
          <span class="hint">leave blank to inherit bot user's roles</span>
        </label>
        <label>
          <span>prefix</span>
          <input type="text" bind:value={sharedPrefix} oninput={markDirty} autocomplete="off" />
        </label>
        <label>
          <span>mv max seconds</span>
          <input type="number" min="1" step="1" bind:value={mvMaxSeconds} oninput={markDirty} />
        </label>
        <label class="wide">
          <span>public url</span>
          <input
            type="url"
            bind:value={publicUrl}
            oninput={markDirty}
            placeholder="https://ytp.example.com"
            autocomplete="off"
          />
        </label>
      </div>
    </section>

    <div class="cards">
      <section class="panel">
        <div class="head">
          <h2>matrix bot</h2>
          <span class="tag {mxPill.cls}">{mxPill.label}</span>
          {#if data.config?.matrix.has_session}<span class="tag">session</span>{/if}
          {#if mxStatus?.since}<span class="hint">since {formatDate(mxStatus.since)}</span>{/if}
          <span class="grow"></span>
          <div class="acts">
            <button
              type="button"
              onclick={() => doBotAction('matrix', 'start')}
              disabled={busyAction !== null || !mxStatus?.enabled || Boolean(mxStatus?.running) || Boolean(mxStatus?.connected)}
            >
              start
            </button>
            <button
              type="button"
              onclick={() => doBotAction('matrix', 'stop')}
              disabled={busyAction !== null || (!mxStatus?.running && !mxStatus?.connected)}
            >
              stop
            </button>
            <button
              type="button"
              onclick={() => doBotAction('matrix', 'restart')}
              disabled={busyAction !== null || !mxStatus?.enabled}
            >
              restart
            </button>
          </div>
        </div>

        {#if mxStatus?.last_error}
          <p class="err banner" role="alert">{mxStatus.last_error}</p>
        {/if}
        {#if mxStatus && Object.keys(mxStatus.detail).length}
          <p class="detail">{detailLine(mxStatus.detail)}</p>
        {/if}

        <div class="fields">
          <label class="chk">
            <input type="checkbox" bind:checked={mxEnabled} onchange={markDirty} />
            <span>enabled</span>
          </label>

          <div class="grid">
            <label class="wide">
              <span>homeserver</span>
              <input
                type="url"
                bind:value={mxHomeserver}
                oninput={markDirty}
                placeholder="https://matrix.org"
                autocomplete="off"
              />
            </label>
            <label>
              <span>user</span>
              <input
                type="text"
                bind:value={mxUser}
                oninput={markDirty}
                placeholder="@bot:matrix.org"
                autocomplete="off"
              />
            </label>
            <label>
              <span>device name</span>
              <input type="text" bind:value={mxDeviceName} oninput={markDirty} autocomplete="off" />
            </label>
            <label>
              <span>prefix</span>
              <input type="text" bind:value={mxPrefix} oninput={markDirty} autocomplete="off" />
            </label>
            <label>
              <span>cooldown (s)</span>
              <input type="number" min="0" step="1" bind:value={mxCooldownSecs} oninput={markDirty} />
            </label>
          </div>

          <div class="secret">
            <label class="grow">
              <span>password</span>
              <input
                type="password"
                bind:value={mxPassword}
                oninput={markDirty}
                disabled={mxClearPassword}
                placeholder={data.config?.matrix.has_password ? 'saved — leave blank to keep' : 'not set'}
                autocomplete="new-password"
              />
            </label>
            <label class="chk">
              <input
                type="checkbox"
                bind:checked={mxClearPassword}
                onchange={() => {
                  if (mxClearPassword) mxPassword = '';
                  markDirty();
                }}
              />
              <span>clear</span>
            </label>
          </div>

          <div class="secret">
            <label class="grow">
              <span>access token</span>
              <input
                type="password"
                bind:value={mxToken}
                oninput={markDirty}
                disabled={mxClearToken}
                placeholder={data.config?.matrix.has_token ? 'saved — leave blank to keep' : 'not set'}
                autocomplete="new-password"
              />
            </label>
            <label class="chk">
              <input
                type="checkbox"
                bind:checked={mxClearToken}
                onchange={() => {
                  if (mxClearToken) mxToken = '';
                  markDirty();
                }}
              />
              <span>clear</span>
            </label>
          </div>

          <label>
            <span>rooms (comma-separated)</span>
            <input type="text" bind:value={mxRooms} oninput={markDirty} placeholder="!room:example.org" />
          </label>
          <label>
            <span>allowed users (comma-separated)</span>
            <input type="text" bind:value={mxUsers} oninput={markDirty} placeholder="@alice:example.org" />
          </label>
          <label>
            <span>admins (comma-separated)</span>
            <input type="text" bind:value={mxAdmins} oninput={markDirty} placeholder="@admin:example.org" />
          </label>
        </div>
      </section>

      <section class="panel">
        <div class="head">
          <h2>discord bot</h2>
          <span class="tag {dcPill.cls}">{dcPill.label}</span>
          {#if dcStatus?.since}<span class="hint">since {formatDate(dcStatus.since)}</span>{/if}
          <span class="grow"></span>
          <div class="acts">
            <button
              type="button"
              onclick={() => doBotAction('discord', 'start')}
              disabled={busyAction !== null || !dcStatus?.enabled || Boolean(dcStatus?.running) || Boolean(dcStatus?.connected)}
            >
              start
            </button>
            <button
              type="button"
              onclick={() => doBotAction('discord', 'stop')}
              disabled={busyAction !== null || (!dcStatus?.running && !dcStatus?.connected)}
            >
              stop
            </button>
            <button
              type="button"
              onclick={() => doBotAction('discord', 'restart')}
              disabled={busyAction !== null || !dcStatus?.enabled}
            >
              restart
            </button>
          </div>
        </div>

        {#if dcStatus?.last_error}
          <p class="err banner" role="alert">{dcStatus.last_error}</p>
        {/if}
        {#if dcStatus && Object.keys(dcStatus.detail).length}
          <p class="detail">{detailLine(dcStatus.detail)}</p>
        {/if}

        <div class="fields">
          <div class="checks">
            <label class="chk">
              <input type="checkbox" bind:checked={dcEnabled} onchange={markDirty} />
              <span>enabled</span>
            </label>
            <label class="chk">
              <input type="checkbox" bind:checked={dcPrefixCommands} onchange={markDirty} />
              <span>prefix commands</span>
            </label>
            <label class="chk">
              <input type="checkbox" bind:checked={dcMessageContent} onchange={markDirty} />
              <span>message content intent</span>
            </label>
            <label class="chk">
              <input type="checkbox" bind:checked={dcUserInstall} onchange={markDirty} />
              <span>slash in DMs &amp; group DMs (user install)</span>
            </label>
          </div>

          <div class="secret">
            <label class="grow">
              <span>bot token</span>
              <input
                type="password"
                bind:value={dcToken}
                oninput={markDirty}
                disabled={dcClearToken}
                placeholder={data.config?.discord.has_token ? 'saved — leave blank to keep' : 'not set'}
                autocomplete="new-password"
              />
            </label>
            <label class="chk">
              <input
                type="checkbox"
                bind:checked={dcClearToken}
                onchange={() => {
                  if (dcClearToken) dcToken = '';
                  markDirty();
                }}
              />
              <span>clear</span>
            </label>
          </div>

          <label>
            <span>prefix</span>
            <input type="text" bind:value={dcPrefix} oninput={markDirty} autocomplete="off" />
          </label>
          <label>
            <span>guilds (comma-separated IDs)</span>
            <input type="text" bind:value={dcGuilds} oninput={markDirty} placeholder="123456789012345678" />
          </label>
          <label>
            <span>channels (comma-separated IDs)</span>
            <input type="text" bind:value={dcChannels} oninput={markDirty} placeholder="123456789012345678" />
          </label>
          <label>
            <span>allowed users (comma-separated IDs)</span>
            <input type="text" bind:value={dcUsers} oninput={markDirty} placeholder="123456789012345678" />
          </label>
          <label>
            <span>roles (comma-separated)</span>
            <input type="text" bind:value={dcRoles} oninput={markDirty} placeholder="role_id:app_role" />
          </label>
        </div>
      </section>
    </div>
  {/if}
</form>

<style>
  .stack { display: flex; flex-direction: column; gap: 1rem; }
  .head { display: flex; align-items: center; flex-wrap: wrap; gap: .5rem .75rem; margin-bottom: .75rem; }
  .head h2 { margin: 0; }
  .grow { flex: 1; }
  .svc { display: flex; align-items: center; flex-wrap: wrap; gap: .45rem .65rem; font-size: .78rem; }
  .k { color: var(--dim); font-size: .7rem; letter-spacing: 1.2px; text-transform: uppercase; }
  code { color: var(--text); font-size: .76rem; }
  .sm { font-size: .72rem; padding: .24rem .55rem; }
  .msg { font-size: .78rem; margin-bottom: .5rem; }
  .ok { color: var(--green); }
  .err { color: var(--red); font-size: .74rem; overflow-wrap: anywhere; }
  .banner {
    background: #1a0f0f;
    border: 1px solid #5a1f1f;
    border-radius: 8px;
    padding: .45rem .65rem;
    margin: 0 0 .65rem;
  }
  .detail { color: var(--dim); font-size: .7rem; margin: 0 0 .65rem; overflow-wrap: anywhere; }
  .cards { display: grid; grid-template-columns: repeat(auto-fit, minmax(340px, 1fr)); gap: 1rem; align-items: start; }
  .fields { display: flex; flex-direction: column; gap: .65rem; }
  .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(170px, 1fr)); gap: .6rem .85rem; }
  .wide { grid-column: 1 / -1; }
  label { display: flex; flex-direction: column; gap: .25rem; color: var(--muted); font-size: .74rem; }
  label input[type=text], label input[type=number], label input[type=password], label input[type=url] { width: 100%; }
  label.chk { flex-direction: row; align-items: center; gap: .45rem; font-size: .78rem; cursor: pointer; }
  .checks { display: flex; flex-wrap: wrap; gap: .5rem 1rem; }
  .secret { display: flex; align-items: flex-end; gap: .65rem; }
  .secret .chk { padding-bottom: .45rem; }
  .acts { display: inline-flex; gap: .3rem; }
  .acts button { font-size: .72rem; padding: .24rem .55rem; }
</style>
