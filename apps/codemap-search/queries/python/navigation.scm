
(call) @nav.call
((decorator (identifier) @dec_name) @nav.call
 (#not-match? @dec_name "^(staticmethod|classmethod|property|overload|abstractmethod|dataclass|override|final)$"))
(decorator (attribute)) @nav.call
(import_statement) @nav.import
(import_from_statement) @nav.import
(assignment) @local.scope
