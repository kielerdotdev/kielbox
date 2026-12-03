import { authedGet } from './auth'
import { limits } from '../server/services/uploads'

export const getMe = authedGet.handler(async ({ context }) => ({
  identity: context.identity.identity,
  kind: context.identity.kind,
  idempotent_share_create: true,
  limits: limits(context.services),
}))
