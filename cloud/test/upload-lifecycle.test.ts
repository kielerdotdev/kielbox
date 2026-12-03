import { expect, it, vi } from 'vitest'
import { runCleanup, STORAGE_RECHECK_MS } from '../src/server/cleanup'
import { buildServices } from '../src/server/context'
import { getItem } from '../src/server/db/items'
import { MIB } from '../src/server/env'
import { abortUpload, completeUpload, createUpload } from '../src/server/services/uploads'
import { deleteItem } from '../src/server/services/items'
import { StorageError } from '../src/server/storage/signer'
import { APP, app, baseEnv, bytes, call } from './helpers'

const input = {
  filename: 'capture.mp4', kind: 'clip' as const, size: 5, captured_at: 1, content_type: 'video/mp4',
}
const who = { kind: 'user' as const, identity: 'test@example.com' }
const day = 24 * 60 * 60 * 1000

function barrier() {
  let signalArrival!: () => void
  let open!: () => void
  const arrived = new Promise<void>((resolve) => { signalArrival = resolve })
  const opened = new Promise<void>((resolve) => { open = resolve })
  return {
    arrived,
    open,
    pause: async () => {
      signalArrival()
      await opened
    },
  }
}

function override<T extends object>(target: T, methods: Partial<T>): T {
  return new Proxy(target, {
    get(target, key) {
      if (Object.hasOwn(methods, key)) return Reflect.get(methods, key)
      const value = Reflect.get(target, key, target)
      return typeof value === 'function' ? value.bind(target) : value
    },
  })
}

async function setup() {
  const svc = buildServices(baseEnv, new URL(APP))
  const { item_id: id } = await createUpload(svc, who, input) as { item_id: string }
  const row = (await getItem(svc.db, id))!
  await svc.bucket.put(row.object_key, bytes(input.size))
  return { svc, row, id }
}

it('keeps completed media when cron and abort act after the cron scan', async () => {
  const { svc, row, id } = await setup()
  const gate = barrier()
  const db = override(svc.db, {
    prepare(sql) {
      const statement = svc.db.prepare(sql)
      if (!sql.includes('ORDER BY created_at')) return statement
      return override(statement, {
        bind: (...values: unknown[]) => {
          const bound = statement.bind(...values)
          return override(bound, {
            async all<T>() {
              const result = await bound.all<T>()
              await gate.pause()
              return result
            },
          })
        },
      })
    },
  })
  const cleanup = runCleanup({ ...svc, db, now: () => row.created_at + 2 * day })
  await gate.arrived
  try {
    await expect(completeUpload(svc, id, undefined)).resolves.toMatchObject({ item: { status: 'ready' } })
    await expect(abortUpload(svc, id)).rejects.toMatchObject({ status: 409 })
  } finally {
    gate.open()
  }
  await expect(cleanup).resolves.toEqual({ removed: 0, failed: 0 })
  const media = await call(app(`/api/items/${id}/media`))
  expect(media.status).toBe(200)
  expect(new Uint8Array(await media.arrayBuffer())).toEqual(bytes(input.size))
})

it('hides deleted media even when object deletion fails and retries storage independently', async () => {
  const { svc, row, id } = await setup()
  await completeUpload(svc, id, undefined)
  const bucket = override(svc.bucket, { delete: vi.fn().mockRejectedValueOnce(new Error('transient storage failure')) })
  await deleteItem({ ...svc, bucket }, id)
  expect(await getItem(svc.db, id)).toBeNull()
  expect((await call(app(`/api/items/${id}/media`))).status).toBe(404)
  expect(await svc.bucket.head(row.object_key)).not.toBeNull()
  await runCleanup({ ...svc, now: () => svc.now() + STORAGE_RECHECK_MS + 1 })
  expect(await svc.bucket.head(row.object_key)).toBeNull()
})

it.each(['abort', 'cron'] as const)('rejects completion when %s claims cleanup during the storage check', async (winner) => {
  const { svc, row, id } = await setup()
  const gate = barrier()
  const bucket = override(svc.bucket, {
    async head(key) {
      const object = await svc.bucket.head(key)
      if (key === row.object_key) await gate.pause()
      return object
    },
  })
  const completion = expect(completeUpload({ ...svc, bucket }, id, undefined)).rejects.toMatchObject({ status: 410 })
  await gate.arrived
  try {
    if (winner === 'abort') await abortUpload(svc, id)
    else await expect(runCleanup({ ...svc, now: () => row.created_at + 2 * day }))
      .resolves.toEqual({ removed: 1, failed: 0 })
  } finally {
    gate.open()
  }
  await completion
  expect(await getItem(svc.db, id)).toBeNull()
  expect((await svc.bucket.list()).objects).toHaveLength(0)
})

it.each(['upload ID write', 'thumbnail signing'] as const)('retries cleanup after %s and a failed abort', async (fault) => {
  const { svc, row, id } = await setup()
  await completeUpload(svc, id, undefined)
  const open = new Set<string>()
  const abort = vi.fn(async (_key: string, uploadId: string) => {
    if (!open.delete(uploadId)) throw new StorageError('NoSuchUpload', 'already closed')
  }).mockRejectedValueOnce(new StorageError('abort_failed', 'temporary failure'))
  const signer = override(svc.signer, {
    async createMultipart() {
      open.add('test-upload')
      return 'test-upload'
    },
    abortMultipart: abort,
    presignPut: fault === 'thumbnail signing'
      ? vi.fn().mockRejectedValue(new Error('thumbnail signing failed'))
      : svc.signer.presignPut.bind(svc.signer),
  })
  const db = override(svc.db, {
    prepare(sql) {
      if (fault === 'upload ID write' && sql.includes('SET upload_id = ?, part_size = ?')) {
        throw new Error('injected failure recording multipart ID')
      }
      return svc.db.prepare(sql)
    },
  })

  await expect(createUpload({ ...svc, db, signer }, who, {
    ...input, size: 12 * MIB, thumbnail: true,
  })).rejects.toMatchObject({ status: 500 })
  expect(open.size).toBe(1)
  expect(await svc.db.prepare('SELECT upload_id FROM items WHERE cleanup_requested = 1').first())
    .toEqual({ upload_id: 'test-upload' })
  await expect(runCleanup({ ...svc, signer })).resolves.toEqual({ removed: 1, failed: 0 })
  expect(open.size).toBe(0)
  expect(abort).toHaveBeenCalledTimes(2)
  expect(await svc.bucket.head(row.object_key)).toMatchObject({ size: input.size })
  expect(await getItem(svc.db, id)).toMatchObject({ status: 'ready' })
})

it('aborts a new multipart directly if D1 cannot record its ID or claim cleanup', async () => {
  const svc = buildServices(baseEnv, new URL(APP))
  const open = new Set<string>()
  const signer = override(svc.signer, {
    async createMultipart() {
      open.add('unrecorded')
      return 'unrecorded'
    },
    async abortMultipart(_key, uploadId) {
      expect(open.delete(uploadId)).toBe(true)
    },
  })
  const db = override(svc.db, {
    prepare(sql) {
      if (sql.includes('UPDATE items')) throw new Error('D1 unavailable after multipart creation')
      return svc.db.prepare(sql)
    },
  })
  await expect(createUpload({ ...svc, db, signer }, who, { ...input, size: 12 * MIB }))
    .rejects.toMatchObject({ status: 500 })
  expect(open.size).toBe(0)
  await expect(runCleanup({ ...svc, signer, now: () => svc.now() + 2 * day }))
    .resolves.toEqual({ removed: 1, failed: 0 })
  expect((await svc.db.prepare('SELECT id FROM items').all()).results).toEqual([])
})

it('retries object deletion after successfully aborting the local multipart', async () => {
  const svc = buildServices(baseEnv, new URL(APP))
  const { item_id: id } = await createUpload(svc, who, { ...input, size: 12 * MIB }) as { item_id: string }
  const bucket = override(svc.bucket, {
    delete: vi.fn().mockRejectedValueOnce(new Error('object deletion temporarily unavailable')),
  })
  await expect(abortUpload({ ...svc, bucket }, id)).rejects.toThrow('object deletion')
  expect(await getItem(svc.db, id)).toMatchObject({ cleanup_requested: 1 })
  await expect(runCleanup(svc)).resolves.toEqual({ removed: 1, failed: 0 })
  expect(await getItem(svc.db, id)).toBeNull()
})
