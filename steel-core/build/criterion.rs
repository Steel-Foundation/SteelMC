use quote::quote;

struct FieldsJson {
    name: String,
    r#type: String,
    optional: bool,
    args: Vec<FieldsJson>,
}
struct CriterionJson {
    id: String,
    fields: Vec<FieldsJson>,
}

fn get_corresponding_rust_type(field_type: &FieldsJson) -> &str {
    match field_type.r#type.as_str() {
        "Holder" => todo!(),
        "HolderSet" => todo!(),
        "ItemPredicate" => todo!(),
        "MinMaxBounds.Ints" => "IntRange",
        "MinMaxBounds.Doubles" => todo!(),
        "StatePropertiesPredicate" => todo!(),
        "PotionsPredicate" => todo!(),
        "ResourceKey" => todo!(),
        "List" => todo!(),
        "MobEffectsPredicate" => todo!(),
        "DamagePredicate" => todo!(),
        "DamageSourcePredicate" => todo!(),
        "LocationPredicate" => todo!(),
        "DistancePredicate" => todo!(),
        "InventoryChangeTrigger.TriggerInstance.Slots" => todo!(),
        "Integer" => todo!(),
        _ => panic!("Unknown field type: {}", field_type.r#type),
    }
}
pub fn build() -> String {
    let output = quote! {};
    output.to_string()
}
