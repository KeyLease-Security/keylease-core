/**
 * Minimal TypeScript lease verifier for a provider request path.
 *
 * Run against Stellar Testnet:
 *
 *   npm install @stellar/stellar-sdk tsx
 *   KEYLEASE_CONTRACT_ID=<C...> \
 *   KEYLEASE_SERVICE_ID=<service id this endpoint sells> \
 *   KEYLEASE_LEASE_ID=<lease id from the request> \
 *   SEP10_AUTHENTICATED_ADDRESS=<address proven by SEP-10> \
 *   npx tsx examples/consumer/verify-lease.ts
 *
 * The script only simulates reads, so it needs no Stellar secret key.
 * Ledger time comes from the RPC network, not the host clock. Any RPC failure
 * or missing lease fails closed with a deny decision.
 */

import {
  Account,
  Contract,
  Networks,
  TransactionBuilder,
  nativeToScVal,
  scValToNative,
  rpc,
} from "@stellar/stellar-sdk";

const DUMMY_SOURCE = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";
const DEFAULT_RPC_URL = "https://soroban-testnet.stellar.org";

export type Lease = {
  lease_id: bigint;
  service_id: bigint;
  consumer: string;
  allocated_calls: number;
  used_calls: number;
  created_at: bigint;
  expires_at: bigint;
  locked_deposit: bigint;
  settled: boolean;
};

export type Service = {
  service_id: bigint;
  provider: string;
  rate_per_call: bigint;
  is_active: boolean;
  endpoint_hash: string;
};

export type Decision =
  | { allowed: true; lease: Lease }
  | { allowed: false; status: 403 | 429 | 503; reason: string };

function deny(status: 403 | 429 | 503, reason: string): Decision {
  return { allowed: false, status, reason };
}

async function simulateRead<T>(
  server: rpc.Server,
  contract: Contract,
  method: string,
  args: ReturnType<typeof nativeToScVal>[],
): Promise<T> {
  const source = new Account(DUMMY_SOURCE, "0");
  const tx = new TransactionBuilder(source, {
    fee: "100",
    networkPassphrase: Networks.TESTNET,
  })
    .addOperation(contract.call(method, ...args))
    .setTimeout(30)
    .build();

  const sim = await server.simulateTransaction(tx);
  if (!rpc.Api.isSimulationSuccess(sim) || !sim.result) {
    throw new Error(`${method} simulation failed`);
  }
  return scValToNative(sim.result.retval) as T;
}

export async function verifyLease(input: {
  rpcUrl: string;
  contractId: string;
  leaseId: bigint;
  expectedServiceId: bigint;
  /** Address proved by SEP-10. Never take this from a request field. */
  authenticatedAddress: string;
}): Promise<Decision> {
  const { rpcUrl, contractId, leaseId, expectedServiceId, authenticatedAddress } = input;

  // SEP-10 must have proved control of a Stellar account before this check.
  if (!/^[GC][A-Z2-7]{55}$/.test(authenticatedAddress)) {
    return deny(403, "missing SEP-10-authenticated address");
  }

  const server = new rpc.Server(rpcUrl);
  const contract = new Contract(contractId);

  try {
    const lease = await simulateRead<Lease>(
      server,
      contract,
      "get_lease",
      [nativeToScVal(leaseId, { type: "u64" })],
    );
    const service = await simulateRead<Service>(
      server,
      contract,
      "get_service",
      [nativeToScVal(expectedServiceId, { type: "u64" })],
    );

    // Ledger time, not the server wall clock. closeTime is unix seconds.
    const latestLedger = await server.getLatestLedger();
    const ledgerTime = BigInt(latestLedger.closeTime);

    if (lease.settled) {
      return deny(403, "lease is settled");
    }
    if (ledgerTime >= lease.expires_at) {
      return deny(403, "lease is expired at ledger time");
    }
    if (authenticatedAddress !== lease.consumer) {
      return deny(403, "authenticated address does not own the lease");
    }
    if (lease.service_id !== expectedServiceId || service.service_id !== expectedServiceId) {
      return deny(403, "lease is not bound to this service");
    }
    if (!service.is_active) {
      return deny(403, "service is not active");
    }
    if (lease.used_calls >= lease.allocated_calls) {
      return deny(429, "lease quota is exhausted");
    }

    return { allowed: true, lease };
  } catch (error) {
    // Unreachable RPC, timeout, or a missing lease must never allow a call.
    const message = error instanceof Error ? error.message : "RPC read failed";
    return deny(503, message);
  }
}

async function main() {
  const contractId = process.env.KEYLEASE_CONTRACT_ID;
  const leaseId = process.env.KEYLEASE_LEASE_ID;
  const serviceId = process.env.KEYLEASE_SERVICE_ID;
  const authenticatedAddress = process.env.SEP10_AUTHENTICATED_ADDRESS;

  if (!contractId || !leaseId || !serviceId || !authenticatedAddress) {
    console.error(
      "Set KEYLEASE_CONTRACT_ID, KEYLEASE_LEASE_ID, KEYLEASE_SERVICE_ID and " +
        "SEP10_AUTHENTICATED_ADDRESS.",
    );
    process.exit(2);
  }

  const decision = await verifyLease({
    rpcUrl: process.env.KEYLEASE_RPC_URL ?? DEFAULT_RPC_URL,
    contractId,
    leaseId: BigInt(leaseId),
    expectedServiceId: BigInt(serviceId),
    authenticatedAddress,
  });

  console.log(JSON.stringify(decision, (_key, value) =>
    typeof value === "bigint" ? value.toString() : value,
  ));
  process.exit(decision.allowed ? 0 : 1);
}

main().catch((error) => {
  console.error(error instanceof Error ? error.message : String(error));
  process.exit(1);
});
