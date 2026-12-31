'use strict';

// Each test process owns its SQLite file, WAL and cached agent id.
// Importing index.js opens the DB, so configure the directory first.
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { after } = require('node:test');

const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'wa-gateway-'));
process.env.WHATSAPP_DB_PATH = path.join(directory, 'messages.db');
const gateway = require('../index.js');

after(() => {
  gateway.db.close();
  fs.rmSync(directory, { recursive: true, force: true });
});

module.exports = gateway;
