// Run by Electron: leaves what a used Electron PadCoding leaves on a PC. An encrypted tunnel token in desktop.json,
// and the start-with-Windows entry, both made by the same Electron calls as desktop/main.js.
import { app, safeStorage } from 'electron';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

app.setName('PadCoding');
app.setPath('userData', path.join(app.getPath('appData'), 'PadCoding'));
app.setAppUserModelId('com.padcoding.desktop');
app.whenReady().then(() => {
  const enc = safeStorage.encryptString('tunnel-token-from-electron').toString('base64');
  const dir = path.join(os.homedir(), '.padcoding');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'desktop.json'), JSON.stringify({ port: 7681, internet: false, preventSleep: true, namedTokenEnc: enc, publicUrl: 'https://pad.example.com' }));
  app.setLoginItemSettings({ openAtLogin: true, args: ['--hidden'] });
  fs.writeFileSync('electron-token.txt', enc);
  app.quit(); // writes Local State, which holds the key
});
