import { authedGet, authedPost } from './auth'
import { createShareWithItemSchema, itemIdSchema, shareHistorySchema } from '../lib/contracts'
import * as shares from '../server/services/shares'
import { getSharePage, requireReady } from '../server/services/items'

export const listShares = authedGet
  .validator(itemIdSchema)
  .handler(({ context, data }) => shares.listShares(context.services, data.id))

export const shareHistory = authedGet
  .validator(shareHistorySchema)
  .handler(async ({ context, data }) => {
    await requireReady(context.services, data.id)
    return getSharePage(context.services, data.id, data.cursor)
  })

export const createShare = authedPost
  .validator(createShareWithItemSchema)
  .handler(({ context, data }) => {
    const { id, ...input } = data
    return shares.createShare(context.services, context.identity, id, input)
  })

export const revokeShare = authedPost
  .validator(itemIdSchema)
  .handler(async ({ context, data }) => {
    await shares.revokeShare(context.services, data.id)
    return { ok: true as const }
  })
