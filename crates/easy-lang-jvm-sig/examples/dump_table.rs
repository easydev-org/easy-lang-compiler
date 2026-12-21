//! Dev utility: dump the semantic signature table for JDK stream/collection classes.
fn main() {
    let root = std::env::args().nth(1).unwrap_or_else(|| String::from("/tmp/jimg/java.base"));
    let classes = [
        "java/lang/Object", "java/lang/String", "java/lang/Integer", "java/lang/Long",
        "java/lang/Double", "java/lang/Number", "java/lang/Comparable", "java/lang/Iterable",
        "java/util/Collection", "java/util/List", "java/util/ArrayList", "java/util/Set",
        "java/util/SequencedCollection", "java/util/AbstractCollection", "java/util/AbstractList",
        "java/util/AbstractSet", "java/util/AbstractMap", "java/util/Iterator",
        "java/util/Map", "java/util/HashMap", "java/util/Optional", "java/util/Comparator",
        "java/util/stream/BaseStream", "java/util/stream/Stream", "java/util/stream/IntStream",
        "java/util/stream/Collector", "java/util/stream/Collectors",
        "java/util/function/Function", "java/util/function/BiFunction", "java/util/function/Predicate",
        "java/util/function/Consumer", "java/util/function/Supplier",
        "java/util/function/UnaryOperator", "java/util/function/BinaryOperator",
        "java/util/function/ToIntFunction", "java/util/function/BiConsumer",
    ];
    let mut files = Vec::new();
    for c in classes {
        let p = format!("{root}/{c}.class");
        match std::fs::read(&p) {
            Ok(b) => files.push(b),
            Err(e) => eprintln!("skip {p}: {e}"),
        }
    }
    print!("{}", easy_lang_jvm_sig::table_for_classes(&files));
}
