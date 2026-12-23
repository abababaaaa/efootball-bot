import {createHash, createPrivateKey, createPublicKey, sign} from 'node:crypto';
import {readFileSync, writeFileSync} from 'node:fs';

const [kind, source, destination, pub] = process.argv.slice(2);
if (!['lexicon','app'].includes(kind)) throw Error('Unknown update kind');
const key = createPrivateKey({key:Buffer.from(process.env.EBOT_UPDATE_KEY,'base64'), format:'der', type:'pkcs8'});
const actual = Buffer.from(createPublicKey(key).export({format:'jwk'}).x,'base64url').toString('hex');
if (key.asymmetricKeyType !== 'ed25519' || actual !== readFileSync(pub,'ascii').trim())
    throw Error('Signing key does not match the pinned public key');
const payload = JSON.stringify(JSON.parse(readFileSync(source,'utf8').replace(/^\uFEFF/,'')));
if (kind === 'lexicon') {
    const {revision, regions, retired_list: retired} = JSON.parse(payload);
    if (!Number.isSafeInteger(revision) || revision <= 0 || !Array.isArray(retired)
        || [...Object.keys(regions), ...retired].sort().join(',') !== 'cn,intl')
        throw Error('Expected one entry per region and a positive revision');
    const valid = s => typeof s === 'string' && s.length > 0 && Buffer.byteLength(s) <= 256;
    for (const {version, phrase_aliases: aliases, never_rewrite: keep = []} of Object.values(regions)) {
        if (version !== 1 || typeof aliases !== 'object' || !aliases || Array.isArray(aliases)
            || !Array.isArray(keep) || Object.keys(aliases).length + keep.length > 1024
            || !keep.every(valid) || !Object.entries(aliases).flat().every(valid))
            throw Error('Invalid lexicon');
    }
}
const sha256 = createHash('sha256').update(payload).digest('hex');
const signature = sign(null,Buffer.from('Ebot-r/v1/'+kind+'\n'+sha256),key).toString('hex');
const envelope = JSON.stringify({payload,sha256,signature});
if (Buffer.byteLength(envelope) > (kind==='app'? 1048575 : 262144)) throw Error('Update too large');
writeFileSync(destination,envelope);
