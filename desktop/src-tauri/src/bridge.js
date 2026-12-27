// Runs before the page. Gives it window.pad: these functions and nothing else (see commands in main.rs).
(() => {
  const { invoke, transformCallback } = window.__TAURI_INTERNALS__;
  const call = (cmd, args) => invoke(cmd, args).catch((e) => { throw new Error(String(e?.message ?? e)); });
  window.pad = Object.freeze({
    state: () => call('state'),
    setInternet: (on) => call('set_internet', { on: !!on }),
    setPreventSleep: (on) => call('set_prevent_sleep', { on: !!on }),
    setAutoStart: (on) => call('set_auto_start', { on: !!on }),
    copy: (text) => call('copy', { text: String(text) }),
    revokeDevice: (id) => call('revoke_device', { id: String(id) }),
    rotateToken: () => call('rotate_token'),
    resetTotp: () => call('reset_totp'),
    saveTunnel: (cfg) => call('save_tunnel', { cfg: cfg ?? {} }),
    installCloudflared: () => call('install_cloudflared'),
    onChange: (cb) => invoke('plugin:event|listen', { event: 'changed', target: { kind: 'Any' }, handler: transformCallback(() => cb()) }),
  });
})();
