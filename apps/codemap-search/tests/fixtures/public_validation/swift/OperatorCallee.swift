struct AllowList {
    let items: [String]

    func contains(_ name: String) -> Bool {
        return items.contains(name)
    }
}

func isMissing(list: AllowList, name: String) -> Bool {
    return !list.contains(name)
}
