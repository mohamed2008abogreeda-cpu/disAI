fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=../../proto");

    tonic_build::configure().compile_protos(
        &[
            "../../proto/fleet/common/v1/common.proto",
            "../../proto/fleet/settings/v1/settings.proto",
            "../../proto/fleet/auth_perms/v1/auth_perms.proto",
            "../../proto/fleet/logs_audit/v1/logs_audit.proto",
            "../../proto/fleet/discord_adapter/v1/discord_adapter.proto",
            "../../proto/fleet/orchestrator/v1/orchestrator.proto",
            "../../proto/fleet/llm_router/v1/llm_router.proto",
            "../../proto/fleet/memory/v1/memory.proto",
            "../../proto/fleet/persona/v1/persona.proto",
            "../../proto/fleet/learning/v1/learning.proto",
            "../../proto/fleet/tools/v1/tools.proto",
            "../../proto/fleet/scheduler/v1/scheduler.proto",
            "../../proto/fleet/voice/v1/voice.proto",
            "../../proto/fleet/media/v1/media.proto",
            "../../proto/fleet/dashboard_api/v1/dashboard_api.proto",
        ],
        &["../../proto"],
    )?;

    Ok(())
}
