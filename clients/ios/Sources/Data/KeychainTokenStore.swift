import Foundation
import Security

/// Stores per-host pairing tokens securely in the iOS Keychain using
/// `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`, keyed by persistent `host_id`
/// so paired devices survive restarts and LAN IP changes.
final class KeychainTokenStore {
    private let service = "com.lanaudiocast.pairing"
    private let deviceIdAccount = "device_id_v1"

    func getOrCreateDeviceId() -> String {
        if let existing = readSecret(account: deviceIdAccount), !existing.isEmpty {
            return existing
        }
        let created = UUID().uuidString.lowercased()
        _ = saveSecret(created, account: deviceIdAccount)
        return created
    }

    func getToken(hostId: String) -> String? {
        let key = tokenAccount(hostId)
        guard !key.isEmpty else { return nil }
        return readSecret(account: key)
    }

    @discardableResult
    func saveToken(hostId: String, rawToken: String) -> Bool {
        let key = tokenAccount(hostId)
        let cleanTok = rawToken.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !key.isEmpty, !cleanTok.isEmpty else { return false }
        return saveSecret(cleanTok, account: key)
    }

    func removeToken(hostId: String) {
        let key = tokenAccount(hostId)
        guard !key.isEmpty else { return }
        deleteSecret(account: key)
    }

    private func tokenAccount(_ hostId: String) -> String {
        let clean = hostId.trimmingCharacters(in: .whitespacesAndNewlines)
        return clean.isEmpty ? "" : "tok_\(clean)"
    }

    private func readSecret(account: String) -> String? {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        guard status == errSecSuccess, let data = item as? Data else {
            return nil
        }
        return String(data: data, encoding: .utf8)
    }

    private func saveSecret(_ value: String, account: String) -> Bool {
        guard let data = value.data(using: .utf8) else { return false }
        let baseQuery: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        let attributes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let updateStatus = SecItemUpdate(baseQuery as CFDictionary, attributes as CFDictionary)
        if updateStatus == errSecSuccess {
            return true
        }
        var addQuery = baseQuery
        for (k, v) in attributes {
            addQuery[k] = v
        }
        let addStatus = SecItemAdd(addQuery as CFDictionary, nil)
        return addStatus == errSecSuccess
    }

    private func deleteSecret(account: String) {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        SecItemDelete(query as CFDictionary)
    }
}
