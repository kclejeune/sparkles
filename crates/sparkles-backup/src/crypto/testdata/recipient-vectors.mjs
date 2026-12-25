// Writes recipient-vectors.json: sample objects of encrypted repositories, made with
// Node's OpenSSL instead of the Rust code that the vectors test. It needs Node 24.7 or
// later with OpenSSL 3.5, for ML-KEM. Every key in the output is a throwaway test key.
//
//   node recipient-vectors.mjs > recipient-vectors.json
import * as c from "node:crypto";

const b64 = (b) => Buffer.from(b).toString("base64");
const utf8 = (s) => Buffer.from(s, "utf8");
const u32 = (n) => {
  const b = Buffer.alloc(4);
  b.writeUInt32LE(n);
  return b;
};
const framed = (parts) =>
  Buffer.concat(parts.flatMap((p) => [u32(p.length), Buffer.from(p)]));
const hkdf = (hash, key, salt, info) =>
  Buffer.from(c.hkdfSync(hash, key, salt, info, 32));
const hmac = (hash, key, data) => c.createHmac(hash, key).update(data).digest();
const seal = (key, nonce, aad, plain) => {
  const cipher = c.createCipheriv("aes-256-gcm", key, nonce);
  cipher.setAAD(aad);
  return Buffer.concat([cipher.update(plain), cipher.final(), cipher.getAuthTag()]);
};

const repository = "6f1c1b52-6a0e-4f0a-9a55-0d6f2f8f1a01";
const repo = Buffer.from(repository.replaceAll("-", ""), "hex");
const created = "2026-01-02T03:04:05Z";
const master = Buffer.alloc(32, 0x42);
const kek = Buffer.alloc(32, 0x24);
const schemes = {
  "sparkles-repo-v1": { hash: "sha256", ids: "hmac-sha256", kdf: "hkdf-sha256", byte: 1 },
  "sparkles-repo-v2": { hash: "sha384", ids: "hmac-sha384-256", kdf: "hkdf-sha384", byte: 2 },
};

function slotAad(slot) {
  const kdf = Buffer.alloc(0);
  const fields = [slot.label, slot.created, slot.source, slot.kekId].map(utf8).concat([kdf]);
  let label = "sparkles/f07/slot-metadata";
  if (slot.format === 3) {
    label = "sparkles/f11/slot-metadata/3";
    fields.push(utf8(slot.scheme), utf8(slot.kem ? JSON.stringify(slot.kem) : ""));
  }
  const id = Buffer.from(slot.id.replaceAll("-", ""), "hex");
  return Buffer.concat([repo, u32(slot.epoch), id, utf8(label), framed(fields)]);
}

function makeSlot(format, scheme, id, label, source, kekId, key, kem) {
  const slot = {
    kind: "sparkles-key-slot", format, id, epoch: 1, label, created, source, kekId,
    nonce: "", ct: "",
  };
  if (format === 3) slot.scheme = scheme;
  if (kem) slot.kem = kem;
  const nonce = c.randomBytes(12);
  const aad = slotAad(slot);
  slot.nonce = b64(nonce);
  slot.ct = b64(seal(key, nonce, aad, master));
  if (kem) {
    const tagKey = hkdf("sha384", master, "", "sparkles/f11/slot-tag");
    const tagged = Buffer.concat([aad, framed([utf8(slot.nonce), utf8(slot.ct)])]);
    slot.tag = hmac("sha384", tagKey, tagged).toString("hex");
  }
  return slot;
}

function symmetricSlot(format, scheme, id) {
  const hash = format === 2 ? "sha256" : "sha384";
  const print = hmac(hash, kek, "sparkles/f07/kek-id").subarray(0, 6).toString("hex");
  return makeSlot(format, scheme, id, "primary", "file", `file:${print}`, kek);
}

function repositoryObjects(name) {
  const { hash, ids, kdf, byte } = schemes[name];
  const sub = (info) => hkdf(hash, master, "", `sparkles/f07/repo/${info}`);
  const descriptor = {
    scheme: name, cipher: "aes-256-gcm", ids, kdf,
    epochs: [{ epoch: 1, state: "active", created }],
    padding: "padme", writeOnly: false,
  };
  const signed = Buffer.concat([
    utf8("sparkles/f07/repo/descriptor"), Buffer.alloc(1), repo, utf8(JSON.stringify(descriptor)),
  ]);
  descriptor.mac = hmac(hash, sub("descriptor"), signed).toString("hex");

  const plain = utf8("piece");
  const id = hmac(hash, sub("id"), plain).subarray(0, 32);
  // codec 0, the length and the piece take 14 bytes, which PADME leaves unpadded
  const inner = Buffer.concat([Buffer.alloc(1), u32(plain.length), Buffer.alloc(4), plain]);
  const blobSalt = c.randomBytes(16);
  const header = Buffer.concat([
    utf8("SPKB"), Buffer.from([1, 0, byte, 0]), u32(1), Buffer.alloc(4), blobSalt,
  ]);
  const blobKey = hkdf(hash, sub("blob"), blobSalt, "sparkles/f07/repo/blob");
  const blob = seal(blobKey, Buffer.alloc(12), Buffer.concat([header, repo, id]), inner);

  const salt = c.randomBytes(16);
  const manifestKey = hkdf(hash, sub("manifest"), salt, "sparkles/f07/repo/manifest");
  const aad = Buffer.concat([repo, u32(1), utf8("nightly")]);
  const manifest = {
    format: byte, kind: "sparkles-backup-sealed", name: "nightly", repositoryId: repository,
    epoch: 1, salt: b64(salt), ct: b64(seal(manifestKey, Buffer.alloc(12), aad, utf8("{}"))),
  };
  return {
    descriptor, manifest,
    blob: { id: id.toString("hex"), bytes: b64(Buffer.concat([header, blob])) },
  };
}

function p384() {
  const pair = c.generateKeyPairSync("ec", { namedCurve: "secp384r1" });
  const jwk = pair.privateKey.export({ format: "jwk" });
  const part = (name) => Buffer.from(jwk[name], "base64url");
  return {
    ...pair, scalar: part("d"), point: Buffer.concat([Buffer.from([4]), part("x"), part("y")]),
  };
}

function mlkem() {
  const pair = c.generateKeyPairSync("ml-kem-1024");
  const point = pair.publicKey.export({ format: "der", type: "spki" }).subarray(-1568);
  const scalar = pair.privateKey.export({ format: "der", type: "pkcs8" }).subarray(-3168);
  // FIPS 203: the decapsulation key holds the encapsulation key after its first part.
  if (!scalar.subarray(1536, 1536 + 1568).equals(point)) throw new Error("unexpected PKCS #8");
  return { ...pair, scalar, point };
}

function recipient(suite, id) {
  const parts = { "ml-kem-1024": [mlkem()], "p384-ml-kem-1024": [mlkem(), p384()], p384: [p384()] };
  const keys = parts[suite];
  const publicKey = Buffer.concat(keys.map((k) => k.point));
  const secretKey = Buffer.concat(keys.map((k) => k.scalar));
  const enc = [];
  const shared = [];
  for (const key of keys) {
    if (key.scalar.length === 48) {
      const ephemeral = p384();
      enc.push(ephemeral.point);
      shared.push(
        c.diffieHellman({ privateKey: ephemeral.privateKey, publicKey: key.publicKey }),
      );
    } else {
      const { sharedKey, ciphertext } = c.encapsulate(key.publicKey);
      enc.push(ciphertext);
      shared.push(sharedKey);
    }
  }
  const encapsulation = Buffer.concat(enc);
  const transcript = c.createHash("sha384")
    .update(framed([utf8(suite), publicKey, encapsulation])).digest();
  const info = Buffer.concat([utf8("sparkles/f11/recipient/1/"), transcript]);
  const key = hkdf("sha384", Buffer.concat(shared), "", info);
  const print = c.createHash("sha384")
    .update(Buffer.concat([utf8(suite), Buffer.alloc(1), publicKey])).digest("hex").slice(0, 12);
  const kekId = `recipient:${print}`;
  const kem = { suite, enc: b64(encapsulation) };
  return {
    suite, kekId,
    recipient: `sparkles-recipient/1 ${suite} ${b64(publicKey)}\n`,
    identity: `sparkles-identity/1 ${suite} ${b64(publicKey)} ${b64(secretKey)}\n`,
    encapsulation: b64(encapsulation),
    kek: key.toString("hex"),
    slot: makeSlot(3, "sparkles-repo-v2", id, "offline", "recipient", kekId, key, kem),
  };
}

const slotId = (n) => `6f1c1b52-6a0e-4f0a-9a55-0d6f2f8f1b0${n}`;
console.log(JSON.stringify({
  comment: "Generated by recipient-vectors.mjs. Every key is a throwaway test key.",
  repository,
  master: master.toString("hex"),
  kek: kek.toString("hex"),
  repositories: Object.keys(schemes).map(repositoryObjects),
  slots: [
    symmetricSlot(2, "sparkles-repo-v1", slotId(1)),
    symmetricSlot(3, "sparkles-repo-v1", slotId(2)),
    symmetricSlot(3, "sparkles-repo-v2", slotId(3)),
  ],
  suites: ["ml-kem-1024", "p384-ml-kem-1024", "p384"].map((s, n) => recipient(s, slotId(4 + n))),
}, null, 2));
