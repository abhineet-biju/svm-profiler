// Capture a signed @solana/kit transaction before sendTransaction.
import { createHash } from 'node:crypto';
import { createRequire } from 'node:module';
import { resolve } from 'node:path';

const SYSTEM = '11111111111111111111111111111111';
const NATIVE = 'NativeLoader1111111111111111111111111111111';
const UPGRADEABLE = 'BPFLoaderUpgradeab1e11111111111111111111111';
const SYSVAR = 'Sysvar1111111111111111111111111111111111111';
const base64 = bytes => Buffer.from(bytes).toString('base64');
const integer = n => JSON.rawJSON(n.toString());

function visible(account) {
    if (account.exists === false || account.lamports === 0n) return null;
    return {
        owner: account.programAddress,
        lamports: integer(account.lamports),
        executable: account.executable,
        data_sha256: createHash('sha256').update(account.data).digest('hex'),
    };
}

function transactionError(sim) {
    const error = sim.err();
    if (typeof error === 'number') {
        // The 1.4.1 native wrapper exposes fieldless enums as numbers. Its Debug
        // prefix contains the upstream variant name, ahead of any program logs.
        const match = /^FailedTransactionMetadata\(FailedTransactionMetadata \{ err: ([A-Za-z][A-Za-z0-9]*), meta: TransactionMetadata \{/.exec(sim.toString());
        if (match) return match[1];
    } else {
        switch (error.constructor.name) {
            case 'TransactionErrorInstructionError': {
                const inner = error.err();
                if (inner?.constructor.name === 'InstructionErrorCustom') {
                    return { InstructionError: [error.index, { Custom: inner.code }] };
                }
                if (typeof inner === 'number') {
                    const match = /^TransactionErrorInstructionError \{ index: (\d+), error: ([A-Za-z][A-Za-z0-9]*) \}$/.exec(error.toString());
                    if (match && Number(match[1]) === error.index) return { InstructionError: [error.index, match[2]] };
                }
                break;
            }
            case 'TransactionErrorDuplicateInstruction':
                return { DuplicateInstruction: error.index };
            case 'TransactionErrorInsufficientFundsForRent':
                return { InsufficientFundsForRent: { account_index: error.accountIndex } };
            case 'TransactionErrorProgramExecutionTemporarilyRestricted':
                return { ProgramExecutionTemporarilyRestricted: { account_index: error.accountIndex } };
        }
    }
    throw new Error('Unrecognized transaction error from litesvm@1.4.1');
}

/**
 * Returns a JSON-serializable candidate fixture with observations from the source VM.
 * Run in the Node test project's directory. Pass its @solana/kit namespace as kit.
 * Supports signed legacy/v0 messages with static accounts and the standard runtime.
 * The Rust profile checks the public observations on each replay.
 */
export function captureLiteSvmCandidate(svm, transaction, name, kit) {
    const require = createRequire(resolve('package.json'));
    const version = require('litesvm/package.json').version;
    if (version !== '1.4.1' || !(svm instanceof require('litesvm').LiteSVM)) {
        throw new Error('Node capture supports the current test project’s litesvm@1.4.1 instance');
    }
    if (typeof JSON.rawJSON !== 'function') throw new Error('Node capture requires JSON.rawJSON for exact u64 values');
    if (typeof name !== 'string' || !name.trim()) throw new Error('Supply a fixture name');
    kit.assertIsFullySignedTransaction(transaction);
    const message = kit.getCompiledTransactionMessageDecoder().decode(transaction.messageBytes);
    if (!['legacy', 0].includes(message.version) || message.addressTableLookups?.length) {
        throw new Error('Node capture supports legacy/v0 transactions with static addresses; Rust capture also supports lookup tables');
    }
    const sim = svm.simulateTransaction(transaction);
    const failed = sim instanceof require('litesvm').FailedTransactionMetadata;
    const error = failed ? transactionError(sim) : null;
    const meta = sim.meta();
    const decodeAddress = kit.getAddressDecoder();
    const accounts = new Map();
    function collect(account) {
        if (accounts.has(account.address)) return;
        if (account.exists === false) {
            accounts.set(account.address, { address: account.address, owner: SYSTEM, lamports: 0 });
            return;
        }
        if (account.programAddress === NATIVE) return;
        accounts.set(account.address, {
            address: account.address, owner: account.programAddress, lamports: integer(account.lamports),
            executable: account.executable, data: base64(account.data), rent_epoch: 0,
        });
        if (account.executable && account.programAddress === UPGRADEABLE) {
            const bytes = Buffer.from(account.data);
            if (bytes.length !== 36 || bytes.readUInt32LE(0) !== 2) throw new Error('Invalid upgradeable program header');
            const storage = svm.getAccount(decodeAddress.decode(bytes.subarray(4)));
            if (!storage.exists) throw new Error('Missing ProgramData account');
            collect(storage);
        }
    }
    for (const address of message.staticAccounts) collect(svm.getAccount(address));
    for (const account of svm.getProgramAccounts(SYSVAR)) collect(account);

    const changes = failed ? null : [];
    for (const account of failed ? [] : sim.postAccounts()) {
        const before = visible(svm.getAccount(account.address));
        const after = visible(account);
        if (JSON.stringify(before) !== JSON.stringify(after)) changes.push({ address: account.address, before, after });
    }
    const returned = meta.returnData();
    return {
        version: 1, name, transaction: kit.getBase64EncodedWireTransaction(transaction),
        accounts: [...accounts.values()],
        node_capture: {
            sdk: `litesvm@${version}`,
            limitations: [
                'Public Node accounts omit rent_epoch. Imported account rent epochs are set to zero.',
                'Feature activations, fee settings, stake weights and native builtins use the Rust runtime preset. The Node wrapper does not expose all of them.',
                'The signed wire message is checked. Recent-blockhash age is not checked on replay.',
                ...(failed ? ['The Node simulator does not return post-accounts for failed transactions.'] : []),
            ],
            error, compute_units: integer(meta.computeUnitsConsumed()), logs: meta.logs(),
            return_program: decodeAddress.decode(returned.programId()),
            return_data_base64: base64(returned.data()), accounts: changes,
        },
    };
}
