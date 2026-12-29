protocol Store {
    func persist(_ value: String)
}

final class MemoryStore: Store {
    func persist(_ value: String) {
        _ = value
    }
}

func saveRecord(store: Store, value: String) {
    store.persist(value)
}
