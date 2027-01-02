use repl_core::{operation_module::*, Copilot, JobDocument, Point};
use serde_json::{json, Value};
const FIXED: &str = include_str!("../../../examples/vanguard.module.json");
const EXTERNAL: &str = include_str!("../../../examples/external.module.json");
const BLOCK: &str = include_str!("../../../examples/short-block.module.json");
const DOUBLE: &str = include_str!("../../../examples/double.module.json");
fn context(start: i64) -> Invocation<'static> {
    Invocation::new("main_01-07", start)
}
fn module(text: &str) -> Value {
    parse_module(text).unwrap()
}
#[test]
fn fixed_keeps_zero_order_and_independent_origins() {
    let source = module(FIXED);
    for base in [0, 1280, 2500] {
        let output = expand(&source, &context(base)).unwrap();
        assert_eq!(
            output
                .job()
                .unwrap()
                .actions
                .iter()
                .map(|a| a.frame)
                .collect::<Vec<_>>(),
            [base, base + 90, base + 90, base + 99]
        );
        assert_eq!(output.rows[2].order, 2);
    }
    assert_eq!(source, module(FIXED));
    let error = expand(&module(EXTERNAL), &context(0)).unwrap_err();
    assert!(
        error.contains("桃金娘") && error.contains("myrtle"),
        "{error}"
    );
}
#[test]
fn block_reuses_only_its_own_instance() {
    let mut input = context(1280);
    let mut source = module(BLOCK);
    assert!(expand(&source, &input).is_err());
    for duration in [0, 15, 30] {
        input.values = json!({"tile":[duration,2],"duration":duration});
        let result = expand(&source, &input).unwrap();
        let job = result.job().unwrap();
        assert_eq!(job.actions[1].location, Some(Point::new(duration, 2)));
        assert_eq!(result.duration, i64::from(duration));
    }
    source["actions"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"bad","at":60,"type":"Skill","target":{"deployment":"place"}}));
    assert!(expand(&source, &input).is_err());
    input.values = json!({"second":[4,2]});
    assert_eq!(expand(&module(DOUBLE), &input).unwrap().duration, 0);
}
#[test]
fn invalid_fields_never_compile() {
    for (key, value) in [
        ("at", json!(-1)),
        ("at", json!(1.5)),
        ("at", json!(91)),
        ("location", json!([4294967296u64, 1])),
        ("direction", json!("north")),
        ("frame", json!(0)),
        ("at", json!({"after":"bagpipe","delta":0})),
    ] {
        let mut source = module(FIXED);
        source["actions"][0][key] = value;
        assert!(expand(&source, &context(0)).is_err(), "{source}");
    }
    assert!(expand(&module(FIXED), &context(i64::MAX)).is_err());
    assert!(JobDocument::parse(FIXED).is_err());
    let raw = r#"{"frame_replicator":true,"stage_name":"s","actions":[{"type":"Output","at":0,"frame":1}]}"#;
    assert!(Copilot::parse(raw).is_err());
    assert!(JobDocument::parse(raw).is_err());
}

#[test]
fn selection_suggests_myrtle_without_assuming_her_deployment() {
    let job = JobDocument::parse(include_str!("../../../examples/test1.json")).unwrap();
    let selected: Vec<_> = job.actions()[2..].iter().map(|a| a.id).collect();
    let source = extract(&job, &selected, None, "selection").unwrap();
    assert_eq!(source["parameters"][0]["suggestion"], json!([3, 2]));
    assert!(expand(&source, &context(1280)).is_err());
    let mut input = context(1280);
    input.values = json!({"tile_a5":[3,2]});
    let result = expand(&source, &input).unwrap();
    assert_eq!(
        result
            .rows
            .iter()
            .map(|r| r.action["frame"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [1280, 1370, 1370, 1379]
    );
    assert_eq!(
        extract(&job, &selected, Some(140), "selection").unwrap()["actions"][0]["at"],
        10
    );
    let mut target = job.clone();
    let first = target.actions()[0].id;
    target.insert_expansion(&result, InsertMode::Merge).unwrap();
    assert_eq!(target.actions()[0].id, first);
    assert_eq!(target.actions().len(), 10);
    assert_eq!(job.actions().len(), 6);
    let (axis, skipped) = repl_core::export_axis(&target);
    assert_eq!(skipped, 0);
    assert_eq!(
        repl_core::import_axis(&axis, &[])
            .document
            .compile()
            .unwrap()
            .actions
            .len(),
        10
    );
}
#[test]
fn nested_boundaries_and_order() {
    let mut parent = new_document("parent");
    parent["actions"] = json!([
 {"id":"a","type":"Call","at":0,"module_id":"short-block","revision":1,"values":{"tile":[1,2]}},
 {"id":"note","type":"Output","at":5},
 {"id":"b","type":"Call","at":15,"module_id":"short-block","revision":1,"values":{"tile":[1,2]}}]);
    assert!(expand(&parent, &context(10)).is_err());
    parent["dependencies"] = json!([module(BLOCK)]);
    let output = expand(&parent, &context(10)).unwrap();
    assert_eq!(
        output.rows.iter().map(|r| r.offset).collect::<Vec<_>>(),
        [0, 5, 15, 15, 30]
    );
    assert_eq!(output.rows[2].action["type"], "Retreat");
    parent["actions"][0]["revision"] = json!(2);
    assert!(expand(&parent, &context(10)).is_err());
    parent["actions"] = json!(vec![json!({"id":"x","at":0,"type":"Output"}); 4097]);
    for (i, a) in parent["actions"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        a["id"] = json!(format!("a{i}"))
    }
    assert!(expand(&parent, &context(0)).unwrap_err().contains("4096"));
}
#[test]
fn rotations_mirror_and_nested_sample_keep_instance_order() {
    let rotate = Formation {
        rotation: 90,
        mirror: false,
    };
    let mut offset = Point::new(1, -3);
    let mut direction = "Right";
    for _ in 0..4 {
        offset = rotate.position(Point::ZERO, offset).unwrap();
        direction = rotate.direction(direction).unwrap();
    }
    assert_eq!(offset, Point::new(1, -3));
    assert_eq!(direction, "Right");
    assert_eq!(rotate.direction("None").unwrap(), "None");
    let mut input = context(1280);
    input.values = json!({"anchor":[3,2],"turn":90});
    let mut doc = module(include_str!("../../../examples/formation.module.json"));
    let output = expand(&doc, &input).unwrap();
    let job = output.job().unwrap();
    assert_eq!(job.actions[0].location, Some(Point::new(3, 2)));
    assert_eq!(job.actions[1].location, Some(Point::new(3, 1)));
    assert_eq!(job.actions[1].direction, repl_core::Direction::Up);
    assert_eq!(job.actions[2].location, job.actions[1].location);
    input.values = json!({"anchor":[3,0],"turn":90});
    assert!(expand(&doc, &input).is_err());
    input.values = json!({"anchor":[3,2],"turn":90});
    doc["dependencies"][0]["actions"][0]["location"]["offset"] = json!([0, 0]);
    assert!(expand(&doc, &input).is_err());
}
#[test]
fn draft_metadata_parameter_cycles_and_precedence() {
    let mut doc = module(BLOCK);
    doc["author_note"] = json!({"original":123});
    change_parameter(&mut doc, "tile", "pos", false).unwrap();
    assert_eq!(doc["actions"][0]["location"]["param"], "pos");
    let saved = doc.clone();
    assert!(change_parameter(&mut doc, "pos", "", true).is_err());
    assert_eq!(saved, doc);
    assert_eq!(module(&doc.to_string())["author_note"]["original"], 123);
    let mut input = context(0);
    input.preset = json!({"pos":{"source":"cursor"},"duration":19});
    assert!(expand(&doc, &input).is_err());
    input.cursor = Some(Point::new(1, 2));
    assert_eq!(expand(&doc, &input).unwrap().duration, 19);
    input.values = json!({"duration":0,"pos":[3,2]});
    let result = expand(&doc, &input).unwrap();
    assert_eq!(result.duration, 0);
    assert_eq!(result.rows[1].action["location"], json!([3, 2]));
    input.values = json!({"duration":{"param":"duration"}});
    assert!(expand(&doc, &input).unwrap_err().contains("环"));
    input.values = json!({"duration":{"param":"pos"}});
    assert!(expand(&doc, &input).is_err());
    doc["parameters"][1]["each_time"] = json!(true);
    input.values = json!({});
    assert!(expand(&doc, &input).is_err());
}
#[test]
fn all_zero_machine_has_only_two_actions_and_finish() {
    use repl_core::{Command, Completion, FrameView, Machine};
    let mut input = context(1280);
    input.values = json!({"second":[4,2]});
    let output = expand(&module(DOUBLE), &input).unwrap();
    let mut machine = Machine::new(output.job().unwrap());
    assert!(machine.take_over(&FrameView {
        frame_id: 99,
        elapsed: 1280,
        in_battle: true,
        one_x: true,
        paused: Some(true),
        trustworthy: true,
        battle_state: "1x_paused".into()
    }));
    for expected in [0, 1] {
        assert!(matches!(machine.next_command(),Command::Execute{index} if index==expected));
        machine.completed(Completion::ActionExecuted);
    }
    assert!(matches!(machine.next_command(), Command::Finish));
    assert_eq!(machine.step_stats().pulses, 0);
}
#[test]
fn shift_moves_boundary_in_one_piece_zero_duration_and_overflow_are_atomic() {
    let original = r#"{"stage_name":"main_01-07","frame_replicator":{},"actions":[{"frame":1500,"type":"Output","extra":42},{"frame":1510,"type":"Output"}]}"#;
    let mut job = JobDocument::parse(original).unwrap();
    let id = job.actions()[0].id;
    let mut input = context(1500);
    input.values = json!({"duration":30,"tile":[3,2]});
    let output = expand(&module(BLOCK), &input).unwrap();
    let mut merge = job.clone();
    merge.insert_expansion(&output, InsertMode::Merge).unwrap();
    assert_eq!(merge.actions()[0].id, id);
    assert_eq!(merge.actions()[2].frame, Some(1510));
    job.insert_expansion(&output, InsertMode::Shift).unwrap();
    assert_eq!(job.actions()[2].id, id);
    assert_eq!(job.root()["actions"][2]["extra"], 42);
    assert_eq!(job.actions()[3].frame, Some(1540));
    input.values = json!({"duration":0,"tile":[3,2]});
    let mut zero = JobDocument::parse(original).unwrap();
    zero.insert_expansion(&expand(&module(BLOCK), &input).unwrap(), InsertMode::Shift)
        .unwrap();
    assert_eq!(zero.actions()[0].id, id);
    assert_eq!(zero.actions()[3].frame, Some(1510));
    let mut max = JobDocument::parse(&original.replace("1510", &i64::MAX.to_string())).unwrap();
    let untouched = max.to_pretty_json().unwrap();
    assert!(max.insert_expansion(&output, InsertMode::Shift).is_err());
    assert_eq!(untouched, max.to_pretty_json().unwrap());
}
#[test]
fn sum_comments_and_cycles() {
    let mut doc = new_document("loop");
    doc["actions"] = json!([{"id":"a","type":"Output","at":{"sum":[5,5]}}]);
    let result = expand(&doc, &context(0)).unwrap();
    assert_eq!(result.duration, 10);
    assert!(result.job().is_err());
    doc["actions"] = json!([{"id":"child","type":"Call","at":0,"module_id":"loop","revision":1}]);
    let mut input = context(0);
    input.dependencies.push(doc.clone());
    assert!(expand(&doc, &input).unwrap_err().contains("循环"));
    let mut parent = new_document("depth0");
    input.dependencies.clear();
    for i in 0..9 {
        let mut child = new_document(&format!("depth{i}"));
        child["actions"] = json!([{"type":"Call","id":"x","at":0,"module_id":format!("depth{}",i+1),"revision":1}]);
        if i == 0 {
            parent = child
        } else {
            input.dependencies.push(child)
        }
    }
    assert!(expand(&parent, &input).unwrap_err().contains("8 层"));
}
