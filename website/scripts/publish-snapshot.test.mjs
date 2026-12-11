import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, it } from 'node:test';
import {
  createR2Client,
  deletePointer,
  encodeObjectKey,
  publishSnapshot,
} from './publish-snapshot.mjs';

function startMockR2Server(handler) {
  return new Promise((resolvePromise) => {
    const server = createServer(async (req, res) => {
      const chunks = [];
      for await (const chunk of req) {
        chunks.push(chunk);
      }
      const body = Buffer.concat(chunks);
      await handler(req, res, body);
    });
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolvePromise({
        server,
        apiBase: `http://127.0.0.1:${port}/client/v4`,
        close: () => new Promise((done) => server.close(done)),
      });
    });
  });
}

describe('publish-snapshot', () => {
  it('encodes path segments while preserving slashes', () => {
    assert.equal(
      encodeObjectKey('snapshots/v0.9/abc123/guides/hello world.html'),
      'snapshots/v0.9/abc123/guides/hello%20world.html',
    );
  });

  it('uploads files concurrently with MIME types, retries 503, and updates pointer last', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'rogrid-snap-test-'));
    try {
      mkdirSync(join(dir, 'nested'), { recursive: true });
      writeFileSync(join(dir, 'index.html'), '<h1>hi</h1>', 'utf8');
      writeFileSync(join(dir, 'app.js'), 'console.log(1)', 'utf8');
      writeFileSync(join(dir, 'nested', 'page.md'), '# doc', 'utf8');

      const seen = [];
      let failedOnce = false;
      const mock = await startMockR2Server((req, res, body) => {
        assert.equal(req.headers.authorization, 'Bearer test-token');
        if (!failedOnce && req.url.endsWith('/app.js')) {
          failedOnce = true;
          res.writeHead(503, { 'Content-Type': 'text/plain' });
          res.end('temporary outage');
          return;
        }
        seen.push({
          method: req.method,
          url: req.url,
          contentType: req.headers['content-type'],
          body: body.toString('utf8'),
        });
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end('{"success":true}');
      });

      try {
        const client = createR2Client({
          accountId: 'acct-1',
          apiToken: 'test-token',
          bucket: 'docs-bucket',
          apiBase: mock.apiBase,
          baseDelayMs: 1,
        });

        const count = await publishSnapshot({
          client,
          sourceDir: dir,
          version: 'v0.9',
          sha: 'deadbeef1234',
          concurrency: 2,
        });

        assert.equal(count, 3);
        assert.equal(failedOnce, true);
        assert.equal(seen.length, 4);

        // Pointer update MUST happen strictly last.
        const last = seen[seen.length - 1];
        assert.equal(last.method, 'PUT');
        assert.equal(
          last.url,
          '/client/v4/accounts/acct-1/r2/buckets/docs-bucket/objects/pointers/v0.9',
        );
        assert.equal(last.contentType, 'text/plain; charset=utf-8');
        assert.equal(last.body, 'deadbeef1234');

        const byUrl = new Map(seen.map((entry) => [entry.url, entry]));
        assert.equal(
          byUrl.get(
            '/client/v4/accounts/acct-1/r2/buckets/docs-bucket/objects/snapshots/v0.9/deadbeef1234/index.html',
          )?.contentType,
          'text/html; charset=utf-8',
        );
        assert.equal(
          byUrl.get(
            '/client/v4/accounts/acct-1/r2/buckets/docs-bucket/objects/snapshots/v0.9/deadbeef1234/app.js',
          )?.contentType,
          'text/javascript; charset=utf-8',
        );
        assert.equal(
          byUrl.get(
            '/client/v4/accounts/acct-1/r2/buckets/docs-bucket/objects/snapshots/v0.9/deadbeef1234/nested/page.md',
          )?.contentType,
          'text/markdown; charset=utf-8',
        );
      } finally {
        await mock.close();
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('does not update pointer when an upload fails permanently', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'rogrid-snap-fail-'));
    try {
      writeFileSync(join(dir, 'index.html'), '<h1>hi</h1>', 'utf8');
      const urls = [];
      const mock = await startMockR2Server((req, res) => {
        urls.push(req.url);
        res.writeHead(403, { 'Content-Type': 'text/plain' });
        res.end('forbidden');
      });

      try {
        const client = createR2Client({
          accountId: 'acct-1',
          apiToken: 'bad-token',
          bucket: 'docs-bucket',
          apiBase: mock.apiBase,
          baseDelayMs: 1,
        });

        await assert.rejects(
          () =>
            publishSnapshot({
              client,
              sourceDir: dir,
              version: 'next',
              sha: 'abc123',
              concurrency: 2,
            }),
          /403/,
        );
        assert.equal(
          urls.some((u) => u.includes('/pointers/')),
          false,
        );
      } finally {
        await mock.close();
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('treats 404 as success when deleting a pointer', async () => {
    let deletedUrl = '';
    const mock = await startMockR2Server((req, res) => {
      assert.equal(req.method, 'DELETE');
      deletedUrl = req.url;
      res.writeHead(404);
      res.end();
    });

    try {
      const client = createR2Client({
        accountId: 'acct-1',
        apiToken: 'test-token',
        bucket: 'docs-bucket',
        apiBase: mock.apiBase,
        baseDelayMs: 1,
      });
      await deletePointer({ client, target: 'next' });
      assert.equal(
        deletedUrl,
        '/client/v4/accounts/acct-1/r2/buckets/docs-bucket/objects/pointers/next',
      );
    } finally {
      await mock.close();
    }
  });
});
