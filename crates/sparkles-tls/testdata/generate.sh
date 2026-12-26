#!/usr/bin/env bash
# Generate the certificates and CRLs of the client authentication tests, valid for a
# hundred years. It needs OpenSSL 3.5 for ML-DSA. The keys of the CAs are not kept, so
# every file is made anew.
set -euo pipefail
cd "$(dirname "$0")"
out=$PWD
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"

piv_auth=2.16.840.1.101.3.2.1.3.13
medium_hardware=2.16.840.1.101.2.1.11.9

cat > ext.cnf << CNF
[ca]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
subjectKeyIdentifier=hash
[issuing]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid
certificatePolicies=$piv_auth,$medium_hardware
[server]
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
[card]
keyUsage=critical,digitalSignature
extendedKeyUsage=clientAuth,1.3.6.1.4.1.311.20.2.2
certificatePolicies=$piv_auth
subjectAltName=@card_names
[card_names]
email=jane.doe@example.mil
otherName.1=1.3.6.1.4.1.311.20.2.3;UTF8:1234567890@mil
otherName.2=1.3.6.1.5.2.2;SEQUENCE:principal
otherName.3=2.16.840.1.101.3.6.6;FORMAT:HEX,OCTETSTRING:d4f810d8210c2c19a0846d83685a08c92ade0a6184f810c3f5
URI=urn:uuid:7b1c5f0e-3f0c-4f0f-9a53-0d6f3a1e2b4c
[principal]
realm=EXP:0,GeneralString:EXAMPLE.MIL
name=EXP:1,SEQUENCE:principal_name
[principal_name]
type=EXP:0,INTEGER:1
parts=EXP:1,SEQUENCE:principal_parts
[principal_parts]
1=GeneralString:jdoe
[software]
extendedKeyUsage=clientAuth
[ambiguous]
extendedKeyUsage=clientAuth
subjectAltName=email:one@example.org,email:two@example.org
[no_usage]
keyUsage=critical,digitalSignature
CNF

p256=(-algorithm EC -pkeyopt ec_paramgen_curve:P-256)
p384=(-algorithm EC -pkeyopt ec_paramgen_curve:P-384)

# self_signed NAME SUBJECT KEY-OPTIONS...
self_signed() {
  openssl genpkey "${@:3}" -out "$1-key.pem"
  openssl req -x509 -new -key "$1-key.pem" -subj "$2" -days 36500 \
    -config ext.cnf -extensions ca -out "$1.pem"
}

# signed NAME ISSUER SECTION SUBJECT KEY-OPTIONS...
signed() {
  openssl genpkey "${@:5}" -out "$1-key.pem"
  openssl req -new -key "$1-key.pem" -subj "$4" -config req.cnf -out "$1.csr"
  # ML-DSA takes no separate digest
  local digest=(-sha384)
  case $2 in ml-dsa-*) digest=() ;; esac
  openssl x509 -req -in "$1.csr" "${digest[@]}" -CA "$2.pem" -CAkey "$2-key.pem" -days 36500 \
    -extfile ext.cnf -extensions "$3" -out "$1.pem"
}

# crl NAME ISSUER LAST-UPDATE NEXT-UPDATE [REVOKED]
crl() {
  mkdir -p "$1.db"
  : > "$1.db/index"
  echo 01 > "$1.db/number"
  cat > "$1.db/cnf" << CNF
[ca]
default_ca=db
[db]
database=$1.db/index
crlnumber=$1.db/number
default_md=sha384
certificate=$2.pem
private_key=$2-key.pem
CNF
  if [ $# -gt 4 ]; then
    openssl ca -config "$1.db/cnf" -revoke "$5.pem"
  fi
  openssl ca -config "$1.db/cnf" -gencrl -crl_lastupdate "$3" -crl_nextupdate "$4" \
    -out "$1.crl"
}

printf '[req]\ndistinguished_name=dn\n[dn]\n' > req.cnf
cat req.cnf >> ext.cnf

self_signed ca "/O=Example/CN=Example Root CA" "${p384[@]}"
signed issuing ca issuing "/O=Example/CN=Example Issuing CA" "${p384[@]}"
signed server ca server "/CN=localhost" "${p256[@]}"
signed card issuing card \
  "/C=US/O=U.S. Government/OU=DoD/OU=PKI/CN=DOE.JANE.Q.1234567890" "${p256[@]}"
signed software issuing software "/CN=jane" "${p256[@]}"
signed ambiguous issuing ambiguous "/CN=jane" "${p256[@]}"
signed no-usage issuing no_usage "/CN=jane" "${p256[@]}"
signed rsa2048 issuing software "/CN=jane" -algorithm RSA -pkeyopt rsa_keygen_bits:2048
signed rsa3072 issuing software "/CN=jane" -algorithm RSA -pkeyopt rsa_keygen_bits:3072

self_signed ml-dsa-ca "/O=Example/CN=Example ML-DSA CA" -algorithm ML-DSA-87
signed ml-dsa-server ml-dsa-ca server "/CN=localhost" -algorithm ML-DSA-87
signed ml-dsa-client ml-dsa-ca software "/CN=jane" -algorithm ML-DSA-87

crl root ca 20250101000000Z 21240101000000Z
crl current issuing 20250101000000Z 21240101000000Z
crl revoked issuing 20250201000000Z 21240101000000Z card
crl expired issuing 20240101000000Z 20240201000000Z

cp ca.pem ml-dsa-ca.pem issuing.pem root.crl current.crl revoked.crl expired.crl "$out"
for name in server ml-dsa-server; do
  cp "$name.pem" "$name-key.pem" "$out"
done
# an identity file holds the certificate, the CA that issued it and the key
for name in card software ambiguous no-usage rsa2048 rsa3072; do
  cat "$name.pem" issuing.pem "$name-key.pem" > "$out/$name.pem"
done
cat ml-dsa-client.pem ml-dsa-client-key.pem > "$out/ml-dsa-client.pem"
