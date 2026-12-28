// Keep one native KeyObject class for validation and cloning. The JS
// prototype reflects the kind of key, including after a worker transfer.
(function keyTypes(base) {
  "use strict";
  class AsymmetricKeyObject extends base.constructor {}
  class PublicKeyObject extends AsymmetricKeyObject {}
  class PrivateKeyObject extends AsymmetricKeyObject {}
  class SecretKeyObject extends base.constructor {}

  const types = {
    asymmetric: AsymmetricKeyObject.prototype,
    public: PublicKeyObject.prototype,
    private: PrivateKeyObject.prototype,
    secret: SecretKeyObject.prototype,
  };
  function move(name, ...targets) {
    const desc = Object.getOwnPropertyDescriptor(base, name);
    for (const target of targets) Object.defineProperty(target, name, desc);
    delete base[name];
  }
  move("symmetricKeySize", types.secret);
  move("asymmetricKeyType", types.asymmetric);
  move("asymmetricKeyDetails", types.asymmetric);
  move("export", types.secret, types.public, types.private);
  move("toCryptoKey", types.secret, types.asymmetric);
  return types;
})
