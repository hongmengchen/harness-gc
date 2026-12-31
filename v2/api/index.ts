// Generated from OpenAPI by harness-core. Keep positional IPC callers type-safe.
import * as client from './client'
export const operations = {
  "status": () => client.callStatus(),
  "scan": (category: Parameters<typeof client.callScan>[0]["category"], root: Parameters<typeof client.callScan>[0]["root"]) => client.callScan({ category, root }),
  "preview": (targets: Parameters<typeof client.callPreview>[0]["targets"], mode: Parameters<typeof client.callPreview>[0]["mode"]) => client.callPreview({ targets, mode }),
  "apply": (key: Parameters<typeof client.callApply>[0]["key"]) => client.callApply({ key }),
  "dismiss": () => client.callDismiss()
} as const

export type Method = keyof typeof operations
export type Args<M extends Method> = Parameters<(typeof operations)[M]>
export type Result<M extends Method> = Awaited<ReturnType<(typeof operations)[M]>>
export function invoke<M extends Method>(method: M, ...args: Args<M>): Promise<Result<M>> {
  if (!Object.hasOwn(operations, method)) throw Error('Invalid plugin method')
  const call = operations[method] as (...args: Args<M>) => Promise<Result<M>>
  return call(...args)
}
