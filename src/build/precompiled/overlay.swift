// Appended only in the private build view. The original package still
// defines products, platforms, conditions, resource rules and link settings.
do {
    let modes: [String: String] = [__MODULES__]
    package.targets = package.targets.flatMap { target -> [Target] in
        let name = target.name
        guard let mode = modes[name] else { return [target] }
        let binary = "SwiftDepotBinary_" + name
        let library = Target.binaryTarget(name: binary, path: "SwiftDepot/\(binary).xcframework")

        // The link anchor pulls the original Swift object into the image.
        // Keep the original name so Bundle.module finds the same bundle.
        let resources = mode == "resources"
        let link = Target.target(
            name: name,
            dependencies: target.dependencies + [.target(name: binary)],
            path: resources ? target.path : "SwiftDepot/\(name)-link",
            sources: ["SwiftDepotLink/link.c"],
            resources: target.resources,
            publicHeadersPath: "SwiftDepotLink/include",
            linkerSettings: target.linkerSettings
        )
        return [link, library]
    }
}
