import { QueryClient, QueryObserver } from '@tanstack/react-query'
import { afterEach, expect, it, vi } from 'vitest'
import { SHARE_REQUEST_CANNOT_BE_REUSED } from '../../src/lib/contracts'
import {
  clearShareDraft, clearShareDrafts, createShareDraft, shareDraftQuery, type FreshShareLink, type ShareDraft,
} from '../../src/lib/share-draft'

const itemId = 'capture-a'
const otherId = 'capture-b'
const options = { expiry: 86_400, allowDownload: true }
type Request = Parameters<Parameters<typeof createShareDraft>[3]>[0]

function linkFor(request: Request): FreshShareLink {
  return {
    url: `https://share.example.test/s/${request.token}`,
    share: {
      id: 'share-a', item_id: itemId, created_at: Date.now(), created_by: 'owner@example.test',
      expires_at: null, revoked_at: null, allow_download: request.allowDownload,
      view_count: 0, last_viewed_at: null,
    },
  }
}

function openPanel(client: QueryClient, id: string) {
  const observer = new QueryObserver<ShareDraft | null>(client, shareDraftQuery(id))
  const close = observer.subscribe(() => undefined)
  return { close, read: () => observer.getCurrentResult().data }
}

afterEach(() => vi.useRealTimers())

it('recovers the same link when creation settles after leaving the item', async () => {
  vi.useFakeTimers()
  const client = new QueryClient()
  let settle: (() => void) | undefined
  const send = vi.fn((request: Request) => new Promise<FreshShareLink>((resolve) => {
    settle = () => resolve(linkFor(request))
  }))

  const first = openPanel(client, itemId)
  const creating = createShareDraft(client, itemId, options, send)
  expect(first.read()?.status).toBe('pending')
  first.close()

  const other = openPanel(client, otherId)
  expect(other.read()).toBeUndefined()
  await expect(createShareDraft(client, itemId, options, send)).resolves.toBe(false)
  expect(send).toHaveBeenCalledOnce()

  settle?.()
  await expect(creating).resolves.toBe(true)
  const reopened = openPanel(client, itemId)
  expect(reopened.read()).toMatchObject({ status: 'ready', link: linkFor(send.mock.calls[0]![0]) })
  expect(other.read()).toBeUndefined()

  clearShareDraft(client, itemId, 'share-a')
  expect(reopened.read()).toBeNull()
  reopened.close()
  other.close()
  client.clear()
})

it('retries with the original options and discards the recovered URL after the retention window', async () => {
  vi.useFakeTimers()
  const client = new QueryClient()
  const send = vi.fn(async (request: Request) => linkFor(request)).mockRejectedValueOnce(new Error('lost response'))
  const first = openPanel(client, itemId)
  const creating = createShareDraft(client, itemId, options, send)
  first.close()
  await expect(creating).rejects.toThrow('lost response')
  const reopened = openPanel(client, itemId)
  expect(reopened.read()?.status).toBe('retry')

  await expect(createShareDraft(client, itemId, { expiry: null, allowDownload: false }, send)).resolves.toBe(true)
  expect(send.mock.calls[1]).toEqual(send.mock.calls[0])
  expect(reopened.read()?.status).toBe('ready')
  reopened.close()

  await vi.advanceTimersByTimeAsync(10 * 60 * 1000)
  const expired = openPanel(client, itemId)
  expect(expired.read()).toBeFalsy()
  expired.close()
  client.clear()
})

it('clears cached links at session expiry and drops any later responses', async () => {
  vi.useFakeTimers()
  const client = new QueryClient()
  const current = openPanel(client, itemId)
  await createShareDraft(client, itemId, options, async (request) => linkFor(request))
  const other = openPanel(client, otherId)
  let settle: (() => void) | undefined
  const creating = createShareDraft(client, otherId, options, (request) => new Promise((resolve) => {
    settle = () => resolve(linkFor(request))
  }))

  clearShareDrafts(client)
  expect(current.read()).toBeNull()
  expect(other.read()).toBeNull()
  settle?.()
  await expect(creating).resolves.toBe(false)
  expect(other.read()).toBeNull()
  current.close()
  other.close()
  client.clear()
})

it('drops an intent the server can no longer recover', async () => {
  vi.useFakeTimers()
  const client = new QueryClient()
  const panel = openPanel(client, itemId)
  const send = vi.fn(async (request: Request) => linkFor(request))
    .mockRejectedValueOnce(new Error(SHARE_REQUEST_CANNOT_BE_REUSED))

  await expect(createShareDraft(client, itemId, options, send)).rejects.toThrow(SHARE_REQUEST_CANNOT_BE_REUSED)
  expect(panel.read()).toBeNull()
  await expect(createShareDraft(client, itemId, options, send)).resolves.toBe(true)
  expect(send.mock.calls[0]?.[0].token).not.toBe(send.mock.calls[1]?.[0].token)

  clearShareDraft(client, itemId)
  panel.close()
  client.clear()
})
