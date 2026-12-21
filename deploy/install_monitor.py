import json
import subprocess
import tempfile
from pathlib import Path

aws = "aws --profile manueldev --region us-east-2".split()
identity = json.loads(subprocess.check_output(aws+["sts","get-caller-identity"]))
if not identity["Arn"].endswith("3649:user/manuel-web"):
    raise SystemExit("Wrong AWS identity")
account = identity["Account"]
param = f"arn:aws:ssm:us-east-2:{account}:parameter/promptlist/monitor/"
logs = f"arn:aws:logs:us-east-2:{account}:log-group:/aws/lambda/promptlist-"


def allow(action, resource):
    return dict(Effect="Allow", Action=action, Resource=resource)


def resource(kind, **props):
    return dict(Type="AWS::"+kind, Properties=props)


def arn(key):
    return {"Fn::GetAtt":[key,"Arn"]}


queue = subprocess.check_output(aws + [
    "cloudformation", "describe-stack-resource", "--stack-name", "promptlist-serverless",
    "--logical-resource-id", "Failures", "--query", "StackResourceDetail.PhysicalResourceId",
    "--output", "text"], text=True).strip()
if not queue.startswith(f"https://sqs.us-east-2.amazonaws.com/{account}/promptlist-serverless-Failures-"):
    raise SystemExit("Unexpected failure queue")
table = subprocess.check_output(aws + [
    "cloudformation", "describe-stack-resource", "--stack-name", "promptlist-serverless",
    "--logical-resource-id", "State", "--query", "StackResourceDetail.PhysicalResourceId",
    "--output", "text"], text=True).strip()
if not table.startswith("promptlist-serverless-State-"):
    raise SystemExit("Unexpected state table")
policy = [
    dict(Effect="Allow", Action="dynamodb:GetItem",
         Resource=f"arn:aws:dynamodb:us-east-2:{account}:table/{table}",
         Condition={"ForAllValues:StringEquals": {"dynamodb:LeadingKeys": ["budget"]},
                    "Null": {"dynamodb:LeadingKeys": "false"}}),
    allow("sqs:GetQueueAttributes", f"arn:aws:sqs:us-east-2:{account}:" + queue.split("/")[-1]),
    allow(["ssm:GetParameter", "ssm:PutParameter"], param+"queue-checkpoint"),
    allow("cloudwatch:GetMetricStatistics","*"),
    allow("logs:FilterLogEvents",[logs+n+":*" for n in ("api","worker")]),
    allow(["logs:CreateLogStream","logs:PutLogEvents"],logs+"monitor:*"),
    allow("ssm:GetParameter",[param+n for n in ("state","test","slack")]),
    allow("ssm:PutParameter",[param+n for n in ("state","test")])
]
role = resource("IAM::Role", AssumeRolePolicyDocument=dict(Version="2012-10-17",Statement=[
    dict(Effect="Allow",Principal=dict(Service="lambda.amazonaws.com"),Action="sts:AssumeRole")]),
    Policies=[dict(PolicyName="Observe",PolicyDocument=dict(Version="2012-10-17",Statement=policy))])
name = "promptlist-monitor"
resources = dict(
    Role=role,
    Logs=resource("Logs::LogGroup", LogGroupName="/aws/lambda/"+name,RetentionInDays=7),
    Monitor=resource("Lambda::Function",FunctionName=name,Role=arn("Role"),Runtime="python3.13",
                     Environment={"Variables":{"QUEUE_URL":queue, "STATE_TABLE":table}}, Handler="index.handler",Timeout=60,MemorySize=256,
                     Code=dict(ZipFile=Path("deploy/monitor.py").read_text())),
    Timer=resource("Events::Rule",ScheduleExpression="rate(5 minutes)",
                   Targets=[dict(Id="Monitor",Arn=arn("Monitor"))]),
    QueueTimer=resource("Events::Rule",ScheduleExpression="rate(5 minutes)",
                        Targets=[dict(Id="Tracker",Arn=arn("Monitor"),Input=json.dumps(dict(task="queue")))]),
    QueuePermission=resource("Lambda::Permission",FunctionName=name,Action="lambda:InvokeFunction",
                             Principal="events.amazonaws.com",SourceArn=arn("QueueTimer")),
    Permission=resource("Lambda::Permission",FunctionName=name,Action="lambda:InvokeFunction",
                        Principal="events.amazonaws.com",SourceArn=arn("Timer")))
resources["Monitor"]["DependsOn"]="Logs"
with tempfile.NamedTemporaryFile(mode="w") as f:
    json.dump(dict(Resources=resources),f)
    f.flush()
    subprocess.run(aws+["cloudformation","deploy","--stack-name",name,"--template-file",f.name,
                        "--capabilities","CAPABILITY_IAM","--no-fail-on-empty-changeset"],check=True)
